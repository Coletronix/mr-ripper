//! Transport-independent SCSI/MMC drive implementation.
//!
//! Used directly by the Linux (`SG_IO`) and Windows (`IOCTL_SCSI_PASS_THROUGH_DIRECT`) backends
//! and by unit tests via a synthetic in-memory transport.

pub mod cdb;
pub mod parse;
pub mod sense;
#[cfg(test)]
mod tests;

use crate::scsi::cdb::{
    DISC_STRUCT_FORMAT_AACS_MKB, DISC_STRUCT_FORMAT_DVD_COPYRIGHT, DISC_STRUCT_MEDIA_BD,
    DISC_STRUCT_MEDIA_DVD, EVENT_CLASS_MEDIA_MASK, FEATURE_CD_READ, GET_CONFIG_RT_ALL,
    GET_CONFIG_RT_ONE, STATUS_BUSY, STATUS_CHECK_CONDITION, STATUS_GOOD, STATUS_TASK_SET_FULL,
    SUBCHANNEL_FORMAT_ISRC, SUBCHANNEL_FORMAT_MCN, TOC_FORMAT_CD_TEXT, TOC_FORMAT_FORMATTED,
    TOC_FORMAT_FULL,
};
use crate::scsi::parse::{
    ConfigurationInfo, InquiryInfo, parse_bd_aacs_mkb_present, parse_dvd_copyright,
    parse_event_status_media, parse_get_configuration, parse_inquiry, parse_mode_sense_2a,
    parse_read_capacity_10, parse_read_capacity_16, parse_subchannel_isrc, parse_subchannel_mcn,
    parse_toc_format0, parse_toc_format2, parse_toc_format5, deinterleave_cdda_c2,
};
use crate::scsi::sense::SenseData;
use crate::types::{DriveInfo, MediaProfile, MediaState};
use log::debug;
use mrr_core::{C2_BYTES, CD_SECTOR, CdAudio, CdDrive, Error, Result, SECTOR, SectorReader, Toc};
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const EJECT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_UA_RETRIES: usize = 4;
const MAX_READY_RETRIES: usize = 12;
const READY_RETRY_DELAY: Duration = Duration::from_millis(250);
const SECTOR_RETRIES: usize = 3;
/// Starts every raw data sector on a CD.
const CD_SYNC: [u8; 12] = [0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0];

/// Where the user data starts in a raw sector: mode 2 has a subheader first.
fn raw_data(sector: &[u8; CD_SECTOR]) -> usize {
    if sector[15] == 2 { 24 } else { 16 }
}

/// Data transfer direction of a SCSI command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataDirection {
    None,
    FromDevice,
    ToDevice,
}

/// Raw outcome of a single SCSI transport execution.
#[derive(Clone, Debug)]
pub struct ScsiResponse {
    pub status: u8,
    pub sense: Vec<u8>,
    pub transferred: usize,
}

/// Low-level OS transport that submits SCSI CDBs to an optical drive.
pub trait ScsiTransport: Send {
    fn execute(
        &mut self,
        cdb: &[u8],
        dir: DataDirection,
        data: &mut [u8],
        timeout: Duration,
    ) -> Result<ScsiResponse>;

    /// Maximum single-command data buffer length in bytes.
    fn max_transfer_bytes(&self) -> usize;
}

/// Outcome of executing a SCSI command after UNIT ATTENTION and BUSY retries.
#[derive(Debug)]
enum ExecResult {
    Ok(usize),
    CheckCondition(Option<SenseData>),
}

/// A SCSI/MMC optical drive driven over any [`ScsiTransport`].
pub struct ScsiDrive<T: ScsiTransport> {
    transport: T,
    info: DriveInfo,
    sector_count: u64,
    c2_supported: Option<bool>,
    /// This drive has reported success for a sector it could not read.
    hides_errors: bool,
    /// Something was read from the disc that is in now.
    has_read: bool,
    /// The last sector with something in it that was read from that disc, to know the disc by.
    witness: Option<(u32, Vec<u8>)>,
    /// The same for an audio CD: its table of contents.
    known_toc: Option<Toc>,
    /// That disc came out. What is in the drive now may be another one, so nothing more is read through this handle.
    disc_left: bool,
}

impl<T: ScsiTransport> ScsiDrive<T> {
    /// Initialise a `ScsiDrive` by probing `INQUIRY`, `GET CONFIGURATION`, and (if media is ready)
    /// `READ CAPACITY`. Opening succeeds even when the tray is empty or open.
    pub fn init(transport: T, path: String, mount_point: Option<PathBuf>) -> Result<Self> {
        let mut drive = Self {
            transport,
            info: DriveInfo { path, mount_point, ..Default::default() },
            sector_count: 0,
            c2_supported: None,
            hides_errors: false,
            has_read: false,
            witness: None,
            known_toc: None,
            disc_left: false,
        };

        if let Ok(inq) = drive.inquiry() {
            drive.info.vendor = inq.vendor;
            drive.info.model = inq.model;
            drive.info.firmware = inq.firmware;
        }

        if let Ok(cfg) = drive.get_configuration(GET_CONFIG_RT_ALL, 0) {
            drive.info.reads_cd = cfg.reads_cd;
            drive.info.reads_dvd = cfg.reads_dvd;
            drive.info.reads_bd = cfg.reads_bd;
            drive.c2_supported = cfg.supports_c2;
        } else if let Ok(mp) = drive.mode_sense_2a() {
            drive.info.reads_cd = mp.reads_cd;
            drive.info.reads_dvd = mp.reads_dvd;
            drive.c2_supported = Some(mp.supports_c2);
        }

        // Best-effort capacity query so `SectorReader::sector_count(&self)` is populated right away
        // when a disc is already in the tray; ignore NoDisc / NotReady errors on an empty tray.
        let _ = drive.refresh_capacity();

        Ok(drive)
    }

    pub fn info(&self) -> &DriveInfo {
        &self.info
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    /// Execute a SCSI command, retrying automatically on `UNIT ATTENTION` and `BUSY`.
    fn exec_raw(
        &mut self,
        cdb: &[u8],
        dir: DataDirection,
        data: &mut [u8],
        timeout: Duration,
    ) -> Result<ExecResult> {
        for attempt in 0..=MAX_UA_RETRIES {
            let resp = self.transport.execute(cdb, dir, data, timeout)?;
            match resp.status {
                STATUS_GOOD => return Ok(ExecResult::Ok(resp.transferred)),
                STATUS_BUSY | STATUS_TASK_SET_FULL => {
                    if attempt == MAX_UA_RETRIES {
                        return Err(Error::other(format!(
                            "SCSI command 0x{:02X} stayed busy after retries",
                            cdb[0]
                        )));
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                STATUS_CHECK_CONDITION => {
                    let parsed = SenseData::parse(&resp.sense);
                    if let Some(ref s) = parsed {
                        if s.is_recovered() {
                            debug!("SCSI 0x{:02X} recovered error: {s}", cdb[0]);
                            return Ok(ExecResult::Ok(resp.transferred));
                        }
                        let reads_data = matches!(cdb.first(), Some(0x28 | 0xA8 | 0xBE));
                        if reads_data && self.has_read && (s.is_media_changed() || s.is_no_medium()) {
                            // A drive that was reset, by a USB adapter for example, says the same of the disc it had.
                            if s.is_media_changed() && attempt < MAX_UA_RETRIES && self.is_same_disc() {
                                debug!("SCSI 0x{:02X}: {s}, but it is the same disc", cdb[0]);
                                continue;
                            }
                            debug!("SCSI 0x{:02X}: the disc came out: {s}", cdb[0]);
                            self.disc_left = true;
                            return Err(Error::NoDisc);
                        }
                        if s.is_unit_attention() && attempt < MAX_UA_RETRIES {
                            debug!("SCSI 0x{:02X} UNIT ATTENTION, retrying: {s}", cdb[0]);
                            continue;
                        }
                    }
                    return Ok(ExecResult::CheckCondition(parsed));
                }
                other => {
                    return Err(Error::other(format!(
                        "SCSI command 0x{:02X} returned unexpected status 0x{other:02X}",
                        cdb[0]
                    )));
                }
            }
        }
        unreachable!("loop always returns")
    }

    /// Whether the disc in the drive is the one that was read from so far.
    fn is_same_disc(&mut self) -> bool {
        let Some((lba, expected)) = self.witness.clone() else {
            return self.known_toc.clone().is_some_and(|known| self.read_toc().is_ok_and(|toc| toc == known));
        };
        let mut sector = vec![0; SECTOR];
        let mut failures = 0;
        for _ in 0..40 {
            // Straight to the drive: what it answers here must not start another such check.
            let Ok(response) = self.transport.execute(&cdb::read_10(lba, 1), DataDirection::FromDevice, &mut sector, DEFAULT_TIMEOUT) else {
                return false;
            };
            let sense = SenseData::parse(&response.sense);
            match response.status {
                STATUS_GOOD => return response.transferred >= SECTOR && sector == expected,
                STATUS_CHECK_CONDITION if sense.as_ref().is_some_and(|s| s.is_no_medium()) => return false,
                // It has to spin up again first.
                STATUS_CHECK_CONDITION if sense.as_ref().is_some_and(|s| s.is_unit_attention() || s.is_becoming_ready()) => {
                    thread::sleep(READY_RETRY_DELAY);
                }
                _ => {
                    failures += 1;
                    if failures == 3 {
                        return false;
                    }
                }
            }
        }
        false
    }

    /// Execute a SCSI command, also waiting briefly if the drive reports "in process of becoming ready".
    fn exec_checked(
        &mut self,
        cdb: &[u8],
        dir: DataDirection,
        data: &mut [u8],
        timeout: Duration,
    ) -> Result<usize> {
        for wait in 0..=MAX_READY_RETRIES {
            match self.exec_raw(cdb, dir, data, timeout)? {
                ExecResult::Ok(n) => return Ok(n),
                ExecResult::CheckCondition(Some(sense)) if sense.is_becoming_ready() => {
                    if wait == MAX_READY_RETRIES {
                        return Err(sense_to_error(cdb[0], Some(sense)));
                    }
                    debug!("drive becoming ready ({sense}), waiting");
                    thread::sleep(READY_RETRY_DELAY);
                }
                ExecResult::CheckCondition(sense) => {
                    return Err(sense_to_error(cdb[0], sense));
                }
            }
        }
        unreachable!("loop always returns")
    }

    pub fn inquiry(&mut self) -> Result<InquiryInfo> {
        let mut buf = [0u8; 96];
        let cdb = cdb::inquiry(buf.len() as u16);
        let n = self.exec_checked(&cdb, DataDirection::FromDevice, &mut buf, DEFAULT_TIMEOUT)?;
        parse_inquiry(&buf[..n.max(36).min(buf.len())])
    }

    /// Explicitly query `REQUEST SENSE` (0x03). Useful when a SATA/ATAPI bridge swallows
    /// `CHECK CONDITION` autosense and reports `STATUS_GOOD` with empty data.
    pub fn request_sense(&mut self) -> Result<Option<SenseData>> {
        let mut buf = [0u8; 32];
        let cdb = cdb::request_sense(buf.len() as u8);
        match self.exec_raw(&cdb, DataDirection::FromDevice, &mut buf, DEFAULT_TIMEOUT)? {
            ExecResult::Ok(n) if n >= 3 => Ok(SenseData::parse(&buf[..n.min(buf.len())])),
            _ => Ok(None),
        }
    }

    pub fn get_configuration(&mut self, rt: u8, starting_feature: u16) -> Result<ConfigurationInfo> {
        // First read the 8-byte header to find the full descriptor length.
        let mut hdr = [0u8; 8];
        let cdb_hdr = cdb::get_configuration(rt, starting_feature, hdr.len() as u16);
        self.exec_checked(&cdb_hdr, DataDirection::FromDevice, &mut hdr, DEFAULT_TIMEOUT)?;
        let data_len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        let total = 4usize.saturating_add(data_len).clamp(8, 8192);

        if total == 8 {
            return parse_get_configuration(&hdr);
        }

        let mut buf = vec![0u8; total];
        let cdb_full = cdb::get_configuration(rt, starting_feature, total as u16);
        let n = self.exec_checked(&cdb_full, DataDirection::FromDevice, &mut buf, DEFAULT_TIMEOUT)?;
        parse_get_configuration(&buf[..n.max(8).min(buf.len())])
    }

    fn mode_sense_2a(&mut self) -> Result<parse::ModePage2aCaps> {
        let mut buf = [0u8; 64];
        let cdb = cdb::mode_sense_10(0x2A, buf.len() as u16);
        let n = self.exec_checked(&cdb, DataDirection::FromDevice, &mut buf, DEFAULT_TIMEOUT)?;
        parse_mode_sense_2a(&buf[..n.min(buf.len())])
    }

    pub fn media_state(&mut self) -> Result<MediaState> {
        // First poll Media Status via GET EVENT STATUS NOTIFICATION (distinguishes tray open vs closed).
        let mut gesn_buf = [0u8; 8];
        let gesn_cdb = cdb::get_event_status_notification(EVENT_CLASS_MEDIA_MASK, 8);
        let event_status = match self.exec_raw(
            &gesn_cdb,
            DataDirection::FromDevice,
            &mut gesn_buf,
            DEFAULT_TIMEOUT,
        )? {
            ExecResult::Ok(n) if n >= 4 => parse_event_status_media(&gesn_buf[..n]).ok().flatten(),
            _ => None,
        };

        if let Some(ev) = event_status {
            if ev.door_open {
                self.sector_count = 0;
                return Ok(MediaState::TrayOpen);
            }
            if !ev.media_present {
                self.sector_count = 0;
                return Ok(MediaState::NoDisc);
            }
        }

        // Confirm readiness with TEST UNIT READY without blocking on spin-up.
        let tur_cdb = cdb::test_unit_ready();
        match self.exec_raw(&tur_cdb, DataDirection::None, &mut [], DEFAULT_TIMEOUT)? {
            ExecResult::Ok(_) => {
                if self.sector_count == 0 {
                    let _ = self.refresh_capacity();
                }
                if self.sector_count == 0 {
                    // Some SATA/ATAPI controllers (e.g. ASMedia ASM1061) return STATUS_GOOD with
                    // zeroed data and empty autosense when a drive rejects an incompatible disc.
                    // Check REQUEST SENSE immediately before GET CONFIGURATION clears the drive's
                    // sense buffer.
                    if let Ok(Some(sense)) = self.request_sense() {
                        if sense.is_tray_open() {
                            return Ok(MediaState::TrayOpen);
                        }
                        if sense.is_no_medium() {
                            return Ok(MediaState::NoDisc);
                        }
                        if sense.is_incompatible_medium() {
                            return Ok(MediaState::Incompatible);
                        }
                        if sense.is_becoming_ready() {
                            return Ok(MediaState::Loading);
                        }
                    }
                    // Audio CDs can report 0 sectors on READ CAPACITY while having a CD profile,
                    // whereas an unrecognized disc reports MediaProfile::None with 0 sectors.
                    if self.profile().ok() == Some(MediaProfile::None) {
                        return Ok(MediaState::Incompatible);
                    }
                }
                Ok(MediaState::Ready)
            }
            ExecResult::CheckCondition(Some(sense)) => {
                if sense.is_tray_open() {
                    self.sector_count = 0;
                    Ok(MediaState::TrayOpen)
                } else if sense.is_no_medium() {
                    self.sector_count = 0;
                    Ok(MediaState::NoDisc)
                } else if sense.is_incompatible_medium() {
                    self.sector_count = 0;
                    Ok(MediaState::Incompatible)
                } else if sense.is_becoming_ready() || sense.sense_key == sense::SK_NOT_READY {
                    self.sector_count = 0;
                    Ok(MediaState::Loading)
                } else {
                    Err(sense_to_error(0x00, Some(sense)))
                }
            }
            ExecResult::CheckCondition(None) => Ok(MediaState::NoDisc),
        }
    }

    pub fn profile(&mut self) -> Result<MediaProfile> {
        let mut hdr = [0u8; 8];
        let cdb = cdb::get_configuration(GET_CONFIG_RT_ONE, 0, hdr.len() as u16);
        self.exec_checked(&cdb, DataDirection::FromDevice, &mut hdr, DEFAULT_TIMEOUT)?;
        let cfg = parse_get_configuration(&hdr)?;
        Ok(cfg.current_profile)
    }

    pub fn eject(&mut self) -> Result<()> {
        // Best-effort unlock before ejecting.
        let _ = self.lock_tray(false);
        let cdb = cdb::start_stop_unit(true, false);
        self.exec_checked(&cdb, DataDirection::None, &mut [], EJECT_TIMEOUT)?;
        self.sector_count = 0;
        Ok(())
    }

    pub fn close_tray(&mut self) -> Result<()> {
        let cdb = cdb::start_stop_unit(true, true);
        self.exec_checked(&cdb, DataDirection::None, &mut [], EJECT_TIMEOUT)?;
        Ok(())
    }

    pub fn lock_tray(&mut self, locked: bool) -> Result<()> {
        let cdb = cdb::prevent_allow_medium_removal(locked);
        self.exec_checked(&cdb, DataDirection::None, &mut [], DEFAULT_TIMEOUT)?;
        Ok(())
    }

    pub fn set_speed_kbps(&mut self, kbps: Option<u32>) -> Result<()> {
        let end_lba = self.sector_count.saturating_sub(1).min(u64::from(u32::MAX)) as u32;
        let end_lba = if end_lba == 0 { u32::MAX } else { end_lba };
        let mut desc = cdb::set_streaming_descriptor(kbps, end_lba);
        let streaming_cdb = cdb::set_streaming(desc.len() as u16);
        let streaming_res =
            self.exec_checked(&streaming_cdb, DataDirection::ToDevice, &mut desc, DEFAULT_TIMEOUT);

        let cd_kbps = match kbps {
            None => 0xFFFF,
            Some(rate) => rate.clamp(1, u32::from(u16::MAX)) as u16,
        };
        let cd_speed_cdb = cdb::set_cd_speed(cd_kbps);
        let cd_speed_res =
            self.exec_checked(&cd_speed_cdb, DataDirection::None, &mut [], DEFAULT_TIMEOUT);

        match (streaming_res, cd_speed_res) {
            (Ok(_), _) | (_, Ok(_)) => Ok(()),
            (Err(e), Err(_)) => Err(e),
        }
    }

    /// Re-query `READ CAPACITY(10)` (and `(16)` if needed) and update the cached sector count.
    pub fn refresh_capacity(&mut self) -> Result<u64> {
        let mut buf10 = [0u8; 8];
        let cdb10 = cdb::read_capacity_10();
        self.exec_checked(&cdb10, DataDirection::FromDevice, &mut buf10, DEFAULT_TIMEOUT)?;
        let (last_lba, block_len) = parse_read_capacity_10(&buf10)?;

        let count = if last_lba == u32::MAX {
            let mut buf16 = [0u8; 32];
            let cdb16 = cdb::read_capacity_16(buf16.len() as u32);
            self.exec_checked(&cdb16, DataDirection::FromDevice, &mut buf16, DEFAULT_TIMEOUT)?;
            let (last64, len16) = parse_read_capacity_16(&buf16)?;
            if last64 == 0 && len16 == 0 { 0 } else { last64.saturating_add(1) }
        } else if last_lba == 0 && block_len == 0 {
            0
        } else {
            u64::from(last_lba) + 1
        };

        self.sector_count = count;
        Ok(count)
    }

    pub fn dvd_has_css(&mut self) -> Result<Option<bool>> {
        let profile = self.profile()?;
        if !profile.is_dvd() {
            return Ok(None);
        }
        let mut buf = [0u8; 8];
        let cdb = cdb::read_disc_structure(
            DISC_STRUCT_MEDIA_DVD,
            0,
            0,
            DISC_STRUCT_FORMAT_DVD_COPYRIGHT,
            buf.len() as u16,
        );
        match self.exec_raw(&cdb, DataDirection::FromDevice, &mut buf, DEFAULT_TIMEOUT)? {
            ExecResult::Ok(n) => {
                let info = parse_dvd_copyright(&buf[..n.min(buf.len())])?;
                Ok(Some(info.has_css()))
            }
            ExecResult::CheckCondition(Some(s)) if s.is_no_medium() => Err(Error::NoDisc),
            ExecResult::CheckCondition(Some(s)) if s.is_illegal_request() => Ok(Some(false)),
            ExecResult::CheckCondition(s) => Err(sense_to_error(cdb[0], s)),
        }
    }

    pub fn blu_ray_has_aacs(&mut self) -> Result<Option<bool>> {
        let profile = self.profile()?;
        if !profile.is_bd() {
            return Ok(None);
        }

        // MMC-6 defines AACS MKB (format 0x83) under Media Type 0x00, though some drives accept
        // Media Type 0x01 (BD). Try 0x00 first, then fall back to 0x01 on ILLEGAL REQUEST.
        for media_type in [DISC_STRUCT_MEDIA_DVD, DISC_STRUCT_MEDIA_BD] {
            let mut buf = [0u8; 64];
            let cdb = cdb::read_disc_structure(
                media_type,
                0,
                0,
                DISC_STRUCT_FORMAT_AACS_MKB,
                buf.len() as u16,
            );
            match self.exec_raw(&cdb, DataDirection::FromDevice, &mut buf, DEFAULT_TIMEOUT)? {
                ExecResult::Ok(n) => {
                    return Ok(Some(parse_bd_aacs_mkb_present(&buf[..n.min(buf.len())])?));
                }
                ExecResult::CheckCondition(Some(s)) if s.is_no_medium() => {
                    return Err(Error::NoDisc);
                }
                ExecResult::CheckCondition(Some(s)) if s.is_copy_protection_error() => {
                    // 0x6F/0x01 ("key not present") means no AACS key/MKB on disc; other 0x6F
                    // errors mean AACS is active and requires authentication.
                    return Ok(Some(s.ascq != 0x01));
                }
                ExecResult::CheckCondition(Some(s)) if s.is_illegal_request() => {
                    continue;
                }
                ExecResult::CheckCondition(s) => return Err(sense_to_error(cdb[0], s)),
            }
        }

        // Fallback: check generic copyright info format 0x01 (CPST == 0x03 or 0x10 indicates AACS).
        let mut buf = [0u8; 8];
        let cdb = cdb::read_disc_structure(
            DISC_STRUCT_MEDIA_DVD,
            0,
            0,
            DISC_STRUCT_FORMAT_DVD_COPYRIGHT,
            buf.len() as u16,
        );
        if let ExecResult::Ok(n) =
            self.exec_raw(&cdb, DataDirection::FromDevice, &mut buf, DEFAULT_TIMEOUT)?
            && let Ok(info) = parse_dvd_copyright(&buf[..n.min(buf.len())])
        {
            return Ok(Some(matches!(info.protection_type, 0x03 | 0x10)));
        }

        Ok(Some(false))
    }

    fn read_blocks_once(&mut self, lba: u64, buf: &mut [u8]) -> Result<ExecResult> {
        let blocks = buf.len() / SECTOR;
        let lba32 = u32::try_from(lba)
            .map_err(|_| Error::other(format!("sector LBA {lba} exceeds 32-bit MMC range")))?;
        let result = if let Ok(blocks16) = u16::try_from(blocks) {
            let cdb = cdb::read_10(lba32, blocks16);
            self.exec_raw(&cdb, DataDirection::FromDevice, buf, DEFAULT_TIMEOUT)?
        } else {
            let cdb = cdb::read_12(lba32, blocks as u32);
            self.exec_raw(&cdb, DataDirection::FromDevice, buf, DEFAULT_TIMEOUT)?
        };
        if matches!(result, ExecResult::Ok(n) if n >= buf.len())
            && let Some(bad) = self.silent_failure(lba32, buf)?
        {
            debug!("sector {bad} came back blank without an error");
            self.hides_errors = true;
            return Ok(ExecResult::CheckCondition(Some(SenseData::unreadable(bad.into()))));
        }
        if matches!(result, ExecResult::Ok(n) if n >= buf.len()) {
            self.has_read = true;
            if let Some(sector) = buf.as_chunks::<SECTOR>().0.last().filter(|s| s.iter().any(|&b| b != 0)) {
                self.witness = Some((lba32 + blocks as u32 - 1, sector.to_vec()));
            }
        }
        Ok(result)
    }

    /// Finds a CD sector that could not be read although the command reported success.
    ///
    /// Some drive and kernel combinations drop the error and hand back zeros for the bad sector
    /// and everything after it in the same transfer. A sector that really was read has its sync
    /// pattern in a raw read, so blank sectors at the end of a transfer are checked that way.
    fn silent_failure(&mut self, lba: u32, buf: &[u8]) -> Result<Option<u32>> {
        let sectors = buf.as_chunks::<SECTOR>().0;
        let blank = sectors.iter().rev().take_while(|s| s.iter().all(|&b| b == 0)).count();
        if blank == 0 || !matches!(self.profile(), Ok(MediaProfile::CdRom | MediaProfile::CdR | MediaProfile::CdRw)) {
            return Ok(None);
        }
        let mut at = lba + (sectors.len() - blank) as u32;
        let end = lba + sectors.len() as u32;
        let most = (self.transport.max_transfer_bytes() / CD_SECTOR).max(1) as u32;
        let mut raw = vec![0; most.min(end - at) as usize * CD_SECTOR];
        while at < end {
            let count = most.min(end - at);
            let raw = &mut raw[..count as usize * CD_SECTOR];
            raw.fill(0);
            match self.exec_raw(&cdb::read_cd_raw(at, count), DataDirection::FromDevice, raw, DEFAULT_TIMEOUT)? {
                ExecResult::Ok(n) if n >= raw.len() => {}
                ExecResult::CheckCondition(Some(sense)) if sense.is_medium_or_read_error() => return Ok(Some(at)),
                // A drive that cannot do raw reads leaves nothing to compare with.
                _ => return Ok(None),
            }
            for (index, sector) in raw.as_chunks::<CD_SECTOR>().0.iter().enumerate() {
                let data = raw_data(sector);
                if !sector.starts_with(&CD_SYNC) || sector[data..data + SECTOR].iter().any(|&b| b != 0) {
                    return Ok(Some(at + index as u32));
                }
            }
            at += count;
        }
        Ok(None)
    }

    /// The data of one CD sector from a raw read, which shows by itself whether the sector was
    /// read. `None` if the drive has no answer that way.
    fn read_verified_sector(&mut self, lba: u64, sector_buf: &mut [u8]) -> Result<Option<()>> {
        let Ok(lba32) = u32::try_from(lba) else { return Ok(None) };
        let unreadable = || Error::BadSector { lba, reason: SenseData::unreadable(lba).to_string() };
        let mut raw = [0; CD_SECTOR];
        match self.exec_raw(&cdb::read_cd_raw(lba32, 1), DataDirection::FromDevice, &mut raw, DEFAULT_TIMEOUT)? {
            ExecResult::Ok(n) if n >= raw.len() => {}
            ExecResult::CheckCondition(Some(sense)) if sense.is_medium_or_read_error() => return Err(unreadable()),
            _ => return Ok(None),
        }
        if !raw.starts_with(&CD_SYNC) {
            return Err(unreadable());
        }
        sector_buf.copy_from_slice(&raw[raw_data(&raw)..][..SECTOR]);
        Ok(Some(()))
    }

    fn read_single_sector_with_retries(&mut self, lba: u64, sector_buf: &mut [u8]) -> Result<()> {
        // Each failure takes the drive seconds of its own retries, so one command has to do.
        if self.hides_errors && self.read_verified_sector(lba, sector_buf)?.is_some() {
            return Ok(());
        }
        let mut last_reason = String::new();
        for attempt in 0..=SECTOR_RETRIES {
            match self.read_blocks_once(lba, sector_buf)? {
                ExecResult::Ok(n) if n >= SECTOR => return Ok(()),
                ExecResult::Ok(n) => {
                    last_reason = format!("short read ({n} of {SECTOR} bytes)");
                }
                ExecResult::CheckCondition(Some(sense)) if sense.is_becoming_ready() => {
                    thread::sleep(READY_RETRY_DELAY);
                    last_reason = sense.to_string();
                }
                ExecResult::CheckCondition(Some(sense)) if sense.is_no_medium() => {
                    return Err(Error::NoDisc);
                }
                ExecResult::CheckCondition(Some(sense)) if sense.is_scrambled_without_auth() => {
                    return Err(css_protected_error());
                }
                ExecResult::CheckCondition(Some(sense)) => {
                    last_reason = sense.to_string();
                    if !sense.is_medium_or_read_error() && attempt > 0 {
                        break;
                    }
                }
                ExecResult::CheckCondition(None) => {
                    last_reason = "CHECK CONDITION with no sense data".to_owned();
                }
            }
            debug!("sector {lba} read attempt {} failed: {last_reason}", attempt + 1);
        }
        Err(Error::BadSector { lba, reason: last_reason })
    }

    fn read_toc(&mut self) -> Result<Toc> {
        // Prefer Full TOC (format 2) so multi-session enhanced CDs get `first_session_leadout`.
        if let Ok(raw) = self.read_toc_raw(TOC_FORMAT_FULL, true, 1)
            && let Ok(toc) = parse_toc_format2(&raw)
        {
            return Ok(toc);
        }
        let raw = self.read_toc_raw(TOC_FORMAT_FORMATTED, false, 0)?;
        parse_toc_format0(&raw)
    }

    fn read_toc_raw(&mut self, format: u8, msf: bool, track_or_session: u8) -> Result<Vec<u8>> {
        let mut hdr = [0u8; 4];
        let cdb_hdr = cdb::read_toc(format, msf, track_or_session, 4);
        self.exec_checked(&cdb_hdr, DataDirection::FromDevice, &mut hdr, DEFAULT_TIMEOUT)?;
        let data_len = u16::from_be_bytes([hdr[0], hdr[1]]) as usize;
        let total = 2usize.saturating_add(data_len).clamp(4, 65535);
        if total <= 4 {
            return Ok(hdr.to_vec());
        }
        let mut buf = vec![0u8; total];
        let cdb_full = cdb::read_toc(format, msf, track_or_session, total as u16);
        let n = self.exec_checked(&cdb_full, DataDirection::FromDevice, &mut buf, DEFAULT_TIMEOUT)?;
        buf.truncate(n.max(4).min(buf.len()));
        Ok(buf)
    }
}

impl<T: ScsiTransport> SectorReader for ScsiDrive<T> {
    fn sector_count(&self) -> u64 {
        self.sector_count
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        if !buf.len().is_multiple_of(SECTOR) {
            return Err(Error::other(format!(
                "buffer size {} is not a multiple of sector size {}",
                buf.len(),
                SECTOR
            )));
        }
        if buf.is_empty() {
            return Ok(());
        }

        if self.disc_left {
            return Err(Error::NoDisc);
        }
        let total_sectors = (buf.len() / SECTOR) as u64;
        if self.sector_count == 0 {
            let _ = self.refresh_capacity();
        }
        if self.sector_count == 0 {
            return Err(Error::NoDisc);
        }
        if lba.checked_add(total_sectors).is_none_or(|end| end > self.sector_count) {
            return Err(Error::other(format!(
                "read of {total_sectors} sector(s) at LBA {lba} exceeds disc capacity ({})",
                self.sector_count
            )));
        }

        let max_sectors = (self.transport.max_transfer_bytes() / SECTOR).max(1);
        let max_bytes = max_sectors * SECTOR;

        if total_sectors == 1 && self.hides_errors {
            return self.read_single_sector_with_retries(lba, buf);
        }

        let mut offset = 0;
        let mut cur_lba = lba;
        while offset < buf.len() {
            let chunk_bytes = (buf.len() - offset).min(max_bytes);
            let chunk_sectors = (chunk_bytes / SECTOR) as u64;
            let slice = &mut buf[offset..offset + chunk_bytes];

            match self.read_blocks_once(cur_lba, slice)? {
                ExecResult::Ok(n) if n >= chunk_bytes => {}
                ExecResult::CheckCondition(Some(sense)) if sense.is_no_medium() => {
                    self.sector_count = 0;
                    return Err(Error::NoDisc);
                }
                ExecResult::CheckCondition(Some(sense)) if sense.is_scrambled_without_auth() => {
                    return Err(css_protected_error());
                }
                ExecResult::Ok(_) | ExecResult::CheckCondition(_) => {
                    // Fall back to single-sector reads with retries so we isolate the exact bad LBA.
                    for i in 0..chunk_sectors {
                        let s_start = (i as usize) * SECTOR;
                        self.read_single_sector_with_retries(
                            cur_lba + i,
                            &mut slice[s_start..s_start + SECTOR],
                        )?;
                    }
                }
            }

            offset += chunk_bytes;
            cur_lba += chunk_sectors;
        }

        Ok(())
    }
}

impl<T: ScsiTransport> CdDrive for ScsiDrive<T> {
    fn model(&self) -> (String, String) {
        (self.info.vendor.clone(), self.info.model.clone())
    }

    fn toc(&mut self) -> Result<Toc> {
        let toc = self.read_toc()?;
        self.known_toc = Some(toc.clone());
        Ok(toc)
    }

    fn supports_c2(&mut self) -> bool {
        if let Some(cached) = self.c2_supported {
            return cached;
        }
        let supported = self
            .get_configuration(GET_CONFIG_RT_ONE, FEATURE_CD_READ)
            .ok()
            .and_then(|c| c.supports_c2)
            .or_else(|| self.mode_sense_2a().ok().map(|m| m.supports_c2))
            .unwrap_or(false);
        self.c2_supported = Some(supported);
        supported
    }

    fn read_audio(&mut self, lba: i32, count: u32, c2: bool) -> Result<CdAudio> {
        if self.disc_left {
            return Err(Error::NoDisc);
        }
        let use_c2 = c2 && self.supports_c2();
        if count == 0 {
            return Ok(CdAudio {
                pcm: Vec::new(),
                c2: if use_c2 { Some(Vec::new()) } else { None },
            });
        }
        let sector_stride = if use_c2 { CD_SECTOR + C2_BYTES } else { CD_SECTOR };
        let max_sectors = (self.transport.max_transfer_bytes() / sector_stride).max(1) as u32;

        let mut pcm = Vec::with_capacity((count as usize) * CD_SECTOR);
        let mut c2_out = if use_c2 {
            Some(Vec::with_capacity((count as usize) * C2_BYTES))
        } else {
            None
        };

        let mut remaining = count;
        let mut cur_lba = lba;
        let mut scratch = vec![0u8; (max_sectors as usize) * sector_stride];

        while remaining > 0 {
            let chunk = remaining.min(max_sectors);
            let want_bytes = (chunk as usize) * sector_stride;
            let cdb = cdb::read_cd_audio(cur_lba, chunk, use_c2);
            let mut got = None;
            for wait in 0..=MAX_READY_RETRIES {
                match self.exec_raw(
                    &cdb,
                    DataDirection::FromDevice,
                    &mut scratch[..want_bytes],
                    DEFAULT_TIMEOUT,
                )? {
                    ExecResult::Ok(n) => {
                        got = Some(n);
                        break;
                    }
                    ExecResult::CheckCondition(Some(s)) if s.is_becoming_ready() => {
                        if wait == MAX_READY_RETRIES {
                            return Err(sense_to_error(cdb[0], Some(s)));
                        }
                        thread::sleep(READY_RETRY_DELAY);
                    }
                    ExecResult::CheckCondition(Some(s)) if s.is_no_medium() => {
                        return Err(Error::NoDisc);
                    }
                    ExecResult::CheckCondition(Some(s)) if s.is_medium_or_read_error() => {
                        return Err(Error::BadSector {
                            lba: cur_lba.max(0) as u64,
                            reason: s.to_string(),
                        });
                    }
                    ExecResult::CheckCondition(s) => return Err(sense_to_error(cdb[0], s)),
                }
            }
            let got = got.expect("loop either returns or sets got");
            if got < want_bytes {
                return Err(Error::BadSector {
                    lba: cur_lba.max(0) as u64,
                    reason: format!("short READ CD transfer ({got} of {want_bytes} bytes)"),
                });
            }
            if let Some(ref mut c2_vec) = c2_out {
                let (chunk_pcm, chunk_c2) =
                    deinterleave_cdda_c2(&scratch[..want_bytes], chunk as usize)?;
                pcm.extend_from_slice(&chunk_pcm);
                c2_vec.extend_from_slice(&chunk_c2);
            } else {
                pcm.extend_from_slice(&scratch[..want_bytes]);
            }

            self.has_read = true;
            remaining -= chunk;
            cur_lba = cur_lba.wrapping_add(chunk as i32);
        }

        Ok(CdAudio { pcm, c2: c2_out })
    }

    fn cd_text(&mut self) -> Result<Option<Vec<u8>>> {
        let mut hdr = [0u8; 4];
        let cdb_hdr = cdb::read_toc(TOC_FORMAT_CD_TEXT, false, 0, 4);
        match self.exec_raw(&cdb_hdr, DataDirection::FromDevice, &mut hdr, DEFAULT_TIMEOUT)? {
            ExecResult::Ok(n) if n >= 4 => {
                let data_len = u16::from_be_bytes([hdr[0], hdr[1]]) as usize;
                let total = 2usize.saturating_add(data_len).min(65535);
                if total <= 4 {
                    return Ok(None);
                }
                let mut buf = vec![0u8; total];
                let cdb_full = cdb::read_toc(TOC_FORMAT_CD_TEXT, false, 0, total as u16);
                let got = self.exec_checked(
                    &cdb_full,
                    DataDirection::FromDevice,
                    &mut buf,
                    DEFAULT_TIMEOUT,
                )?;
                parse_toc_format5(&buf[..got.min(buf.len())])
            }
            ExecResult::Ok(_) => Ok(None),
            ExecResult::CheckCondition(Some(s)) if s.is_no_medium() => Err(Error::NoDisc),
            ExecResult::CheckCondition(Some(s)) if s.is_illegal_request() => Ok(None),
            ExecResult::CheckCondition(s) => Err(sense_to_error(cdb_hdr[0], s)),
        }
    }

    fn isrc(&mut self, track: u8) -> Result<Option<String>> {
        let mut buf = [0u8; 24];
        let cdb = cdb::read_sub_channel(SUBCHANNEL_FORMAT_ISRC, track, buf.len() as u16);
        match self.exec_raw(&cdb, DataDirection::FromDevice, &mut buf, DEFAULT_TIMEOUT)? {
            ExecResult::Ok(n) if n >= 24 => parse_subchannel_isrc(&buf[..n]),
            ExecResult::Ok(_) => Ok(None),
            ExecResult::CheckCondition(Some(s)) if s.is_no_medium() => Err(Error::NoDisc),
            ExecResult::CheckCondition(Some(s)) if s.is_illegal_request() => Ok(None),
            ExecResult::CheckCondition(s) => Err(sense_to_error(cdb[0], s)),
        }
    }

    fn catalog_number(&mut self) -> Result<Option<String>> {
        let mut buf = [0u8; 24];
        let cdb = cdb::read_sub_channel(SUBCHANNEL_FORMAT_MCN, 0, buf.len() as u16);
        match self.exec_raw(&cdb, DataDirection::FromDevice, &mut buf, DEFAULT_TIMEOUT)? {
            ExecResult::Ok(n) if n >= 24 => parse_subchannel_mcn(&buf[..n]),
            ExecResult::Ok(_) => Ok(None),
            ExecResult::CheckCondition(Some(s)) if s.is_no_medium() => Err(Error::NoDisc),
            ExecResult::CheckCondition(Some(s)) if s.is_illegal_request() => Ok(None),
            ExecResult::CheckCondition(s) => Err(sense_to_error(cdb[0], s)),
        }
    }

    fn set_speed(&mut self, speed: Option<u32>) -> Result<()> {
        // 1x CD audio/data = 176.4 kB/s.
        let kbps = speed.map(|x| x.saturating_mul(1764).saturating_add(5) / 10);
        self.set_speed_kbps(kbps)
    }
}

fn css_protected_error() -> Error {
    Error::Protected {
        what: "DVD".to_owned(),
        hint: "This disc is encrypted with CSS; install libdvdcss to read it.".to_owned(),
    }
}

fn sense_to_error(opcode: u8, sense: Option<SenseData>) -> Error {
    match sense {
        Some(s) if s.is_no_medium() => Error::NoDisc,
        Some(s) if s.is_scrambled_without_auth() => css_protected_error(),
        Some(s) => Error::other(format!("SCSI command 0x{opcode:02X} failed: {s}")),
        None => Error::other(format!(
            "SCSI command 0x{opcode:02X} failed with CHECK CONDITION (no sense data)"
        )),
    }
}

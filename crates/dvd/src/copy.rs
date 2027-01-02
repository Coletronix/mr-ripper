//! Title copying engine: continuous clock rewriting, multi-angle ILVU traversal,
//! 64-sector batched reads with per-sector retry and padding fallback, and subtitle delivery.

use crate::mpeg::{
    add_33, make_padding_pack, parse_nav_pack, rebase_subpicture_pack, rewrite_pack_timestamps,
    signed_diff_33, sub_33,
};
use crate::reader::VtsVobMap;
use crate::vobsub::{SubpictureInfo, SubtitleSink};
use mrr_core::{CancelToken, Error, Event, EventSink, LogLevel, Presence, Progress, Result, SECTOR, SectorReader, SpeedEma};
use std::io::Write;
use std::time::{Duration, Instant};

/// Number of 2048-byte sectors read per batch (128 KiB).
const BATCH_SECTORS: usize = 64;
/// Attempts per individual sector after a batch read fails.
const MAX_SECTOR_RETRIES: u32 = 3;
/// Minimum interval between `Event::Progress` updates (~8 Hz).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(125);
/// Mid-cell timestamp jump thresholds (90 kHz ticks).
const MID_CELL_BACKWARD_JUMP: i64 = -9_000;
const MID_CELL_FORWARD_JUMP: i64 = 900_000;
/// Maximum plausible VOBU lead (`vobu_s_ptm - scr`) at title start (1 second).
const MAX_INITIAL_LEAD_90K: u64 = 90_000;
/// Fallback initial lead (~0.28s) when the first pack's SCR/PTM delta is out of range.
const DEFAULT_INITIAL_LEAD_90K: u64 = 25_257;

/// Statistics returned by [`crate::DvdScan::copy_title`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CopyStats {
    pub bytes_written: u64,
    pub sectors_read: u64,
    pub bad_sectors: u64,
    pub recovered_sectors: u64,
    pub nav_packs_dropped: u64,
    pub padding_packs: u64,
    /// Sectors that were read but hold no MPEG pack, such as zeros; they are left out.
    pub dropped_sectors: u64,
    /// What could be read so far, to notice when the disc is gone.
    presence: Presence,
}

/// One cell in a title's PGC sequence, ready for angle selection and playback.
#[derive(Clone, Debug)]
pub(crate) struct PlannedCell {
    pub pgcn: u16,
    pub cell_index_1based: u8,
    pub block_mode: u8,
    pub block_type: u8,
    pub interleaved: bool,
    pub stc_discontinuity: bool,
    pub first_sector: u32,
    pub first_ilvu_end_sector: u32,
    pub last_sector: u32,
    pub vob_id: u16,
    pub cell_id: u8,
    pub playback_time: Duration,
}

/// Internal playback plan for one scanned title.
#[derive(Clone, Debug)]
pub(crate) struct TitlePlan {
    pub title_id: u32,
    pub vts_nr: u8,
    pub angles: u8,
    pub all_cells: Vec<PlannedCell>,
    /// Cells left out because no player reaches them, as `PGC/cell`.
    pub left_out: Vec<String>,
    pub subpictures: Vec<SubpictureInfo>,
}

/// Pick the cells to play for a 1-based `angle`, skipping other angles inside angle blocks.
pub(crate) fn select_cells_for_angle(cells: &[PlannedCell], angle: u8) -> Vec<PlannedCell> {
    let angle_idx = usize::from(angle.saturating_sub(1));
    let mut selected = Vec::with_capacity(cells.len());
    let mut i = 0;

    while i < cells.len() {
        let c = &cells[i];
        if c.block_type == 1 && c.block_mode == 1 {
            // Collect all cells belonging to this angle block.
            let start = i;
            i += 1;
            while i < cells.len() && cells[i].block_type == 1 && cells[i].block_mode != 1 {
                let is_last = cells[i].block_mode == 3;
                i += 1;
                if is_last {
                    break;
                }
            }
            let block = &cells[start..i];
            let pick = angle_idx.min(block.len() - 1);
            selected.push(block[pick].clone());
        } else if c.block_type == 1 && (c.block_mode == 2 || c.block_mode == 3) {
            // Stray angle block tail in a malformed IFO; skip safely.
            i += 1;
        } else {
            selected.push(c.clone());
            i += 1;
        }
    }

    selected
}

struct ClockState {
    initialized: bool,
    base_ptm: u64,
    delta: u64,
    out_ptm_cursor: u64,
    last_in_vobu_e_ptm: Option<u64>,
    last_out_scr: (u64, u16),
    at_cell_start: bool,
    prev_vob_id: Option<u16>,
}

impl ClockState {
    fn new() -> Self {
        Self {
            initialized: false,
            base_ptm: 0,
            delta: 0,
            out_ptm_cursor: 0,
            last_in_vobu_e_ptm: None,
            last_out_scr: (0, 0),
            at_cell_start: true,
            prev_vob_id: None,
        }
    }

    fn begin_cell(&mut self) {
        self.at_cell_start = true;
    }

    fn on_nav_pack(&mut self, nav: &crate::mpeg::NavPack, cell: &PlannedCell) {
        let in_s_32 = nav.vobu_s_ptm;
        let in_e_32 = if nav.vobu_e_ptm != 0 {
            nav.vobu_e_ptm
        } else {
            nav.vobu_se_e_ptm
        };
        if in_s_32 == 0 && in_e_32 == 0 {
            return;
        }
        // Align 32-bit PCI PTM to the upper bit of 33-bit SCR if SCR has bit 32 set.
        let mut in_s = u64::from(in_s_32);
        if sub_33(in_s, nav.scr_base) > MAX_INITIAL_LEAD_90K {
            let hi = in_s | (1u64 << 32);
            if sub_33(hi, nav.scr_base) <= MAX_INITIAL_LEAD_90K {
                in_s = hi;
            }
        }
        let vobu_dur = u64::from(in_e_32.wrapping_sub(in_s_32));
        let in_e = add_33(in_s, vobu_dur);

        if !self.initialized {
            let lead = sub_33(in_s, nav.scr_base);
            let base = if lead <= MAX_INITIAL_LEAD_90K {
                lead
            } else {
                DEFAULT_INITIAL_LEAD_90K
            };
            self.base_ptm = base;
            self.delta = sub_33(base, in_s);
            self.last_out_scr = (add_33(nav.scr_base, self.delta), 0);
            self.initialized = true;
        } else {
            let need_reanchor = if self.at_cell_start {
                cell.stc_discontinuity
                    || self.prev_vob_id != Some(cell.vob_id)
                    || self.last_in_vobu_e_ptm != Some(in_s)
            } else if let Some(prev_e) = self.last_in_vobu_e_ptm {
                let gap = signed_diff_33(in_s, prev_e);
                !(MID_CELL_BACKWARD_JUMP..=MID_CELL_FORWARD_JUMP).contains(&gap)
            } else {
                false
            };

            if need_reanchor {
                self.delta = sub_33(self.out_ptm_cursor, in_s);
            }
        }

        if vobu_dur < (1u64 << 31) {
            self.out_ptm_cursor = add_33(add_33(in_s, self.delta), vobu_dur);
        }
        self.last_in_vobu_e_ptm = Some(in_e);
        self.prev_vob_id = Some(cell.vob_id);
        self.at_cell_start = false;
    }

    fn ensure_initialized_from_data(&mut self, first_pts: Option<u64>, scr: Option<(u64, u16)>) {
        if !self.initialized {
            self.base_ptm = first_pts.unwrap_or(0);
            self.delta = 0;
            self.out_ptm_cursor = self.base_ptm;
            if let Some(s) = scr {
                self.last_out_scr = s;
            }
            self.initialized = true;
            self.at_cell_start = false;
        }
    }
}

struct ProgressTracker<'a> {
    sink: &'a dyn EventSink,
    total_bytes: u64,
    done_bytes: u64,
    last_done_bytes: u64,
    last_sample: Instant,
    last_emit: Instant,
    speed: SpeedEma,
    last_lba: Option<u64>,
}

impl<'a> ProgressTracker<'a> {
    fn new(sink: &'a dyn EventSink, total_bytes: u64) -> Self {
        let now = Instant::now();
        Self {
            sink,
            total_bytes,
            done_bytes: 0,
            last_done_bytes: 0,
            last_sample: now,
            last_emit: now.checked_sub(PROGRESS_INTERVAL).unwrap_or(now),
            speed: SpeedEma::default(),
            last_lba: None,
        }
    }

    fn advance(&mut self, bytes: u64, lba: u64) {
        self.done_bytes = self.done_bytes.saturating_add(bytes);
        self.last_lba = Some(lba);
        let now = Instant::now();
        if now.duration_since(self.last_emit) >= PROGRESS_INTERVAL {
            self.emit(now);
        }
    }

    fn emit(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.last_sample);
        let delta_bytes = self.done_bytes.saturating_sub(self.last_done_bytes);
        let bps = self.speed.update(delta_bytes, dt);
        self.last_done_bytes = self.done_bytes;
        self.last_sample = now;
        self.sink.send(Event::Progress(Progress {
            done: self.done_bytes.min(self.total_bytes.max(self.done_bytes)),
            total: self.total_bytes,
            bytes_per_second: bps,
            lba: self.last_lba,
        }));
        self.last_emit = now;
    }

    fn finish(&mut self) {
        self.emit(Instant::now());
    }
}

/// Copy one title (at the chosen 1-based `angle`) into `out` as a continuous MPEG-2 PS stream.
#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_title_impl(
    plan: &TitlePlan,
    vob_map: &VtsVobMap,
    angle: u8,
    source: &mut dyn SectorReader,
    out: &mut dyn Write,
    mut subs: Option<&mut dyn SubtitleSink>,
    sink: &dyn EventSink,
    cancel: &CancelToken,
) -> Result<CopyStats> {
    let cells = select_cells_for_angle(&plan.all_cells, angle);
    if cells.is_empty() {
        return Err(Error::malformed(format!(
            "title {} has no playable cells",
            plan.title_id
        )));
    }

    if let Some(sub_sink) = subs.as_deref_mut() {
        sub_sink.init(&plan.subpictures)?;
    }

    if !plan.left_out.is_empty() {
        sink.send(Event::Log {
            level: LogLevel::Info,
            message: format!(
                "Left out what the disc's own commands always jump over (PGC/cell): {}",
                plan.left_out.join(", ")
            ),
        });
    }

    let enabled_substreams: Vec<u8> = plan.subpictures.iter().map(|s| s.substream_id).collect();
    let total_bytes = estimate_total_bytes(&cells, plan.angles);
    let mut progress = ProgressTracker::new(sink, total_bytes);
    let mut clock = ClockState::new();
    let mut stats = CopyStats::default();
    let mut batch_buf = vec![0u8; BATCH_SECTORS * SECTOR];

    for cell in &cells {
        cancel.check()?;
        clock.begin_cell();

        let is_interleaved = cell.interleaved
            || (cell.first_ilvu_end_sector != 0
                && cell.first_ilvu_end_sector >= cell.first_sector
                && cell.first_ilvu_end_sector < cell.last_sector);

        if !is_interleaved {
            copy_sector_run(
                u64::from(cell.first_sector),
                u64::from(cell.last_sector),
                cell,
                vob_map,
                &enabled_substreams,
                source,
                out,
                &mut subs,
                &mut clock,
                &mut stats,
                &mut progress,
                sink,
                cancel,
                &mut batch_buf,
                None,
            )?;
        } else {
            copy_interleaved_cell(
                cell,
                vob_map,
                &enabled_substreams,
                source,
                out,
                &mut subs,
                &mut clock,
                &mut stats,
                &mut progress,
                sink,
                cancel,
                &mut batch_buf,
            )?;
        }
    }

    out.flush()?;
    if let Some(sub_sink) = subs {
        sub_sink.finish()?;
    }
    progress.finish();

    Ok(stats)
}

#[derive(Default)]
struct IlvuTracker {
    /// Updated end sector of the current ILVU from DSI `ilvu_ea`.
    ilvu_end: Option<u64>,
    /// Next ILVU start sector and size from DSI `ilvu_sa` / `size`.
    next_ilvu_start: Option<u64>,
    next_ilvu_size: u64,
    /// Set when a NAV pack in this ILVU marks `unit_end` with no further ILVU.
    reached_final_ilvu: bool,
}

#[allow(clippy::too_many_arguments)]
fn copy_interleaved_cell(
    cell: &PlannedCell,
    vob_map: &VtsVobMap,
    enabled_substreams: &[u8],
    source: &mut dyn SectorReader,
    out: &mut dyn Write,
    subs: &mut Option<&mut dyn SubtitleSink>,
    clock: &mut ClockState,
    stats: &mut CopyStats,
    progress: &mut ProgressTracker<'_>,
    sink: &dyn EventSink,
    cancel: &CancelToken,
    batch_buf: &mut [u8],
) -> Result<()> {
    let cell_last = u64::from(cell.last_sector);
    let mut cur_start = u64::from(cell.first_sector);
    let mut hint_end = if cell.first_ilvu_end_sector >= cell.first_sector
        && u64::from(cell.first_ilvu_end_sector) <= cell_last
    {
        u64::from(cell.first_ilvu_end_sector)
    } else {
        cell_last
    };

    while cur_start <= cell_last {
        cancel.check()?;
        let mut tracker = IlvuTracker {
            ilvu_end: Some(hint_end),
            ..IlvuTracker::default()
        };

        let end_reached = copy_sector_run(
            cur_start,
            cell_last,
            cell,
            vob_map,
            enabled_substreams,
            source,
            out,
            subs,
            clock,
            stats,
            progress,
            sink,
            cancel,
            batch_buf,
            Some(&mut tracker),
        )?;

        if tracker.reached_final_ilvu || end_reached >= cell_last {
            break;
        }

        if let Some(next_start) = tracker.next_ilvu_start
            && next_start > end_reached
            && next_start <= cell_last
        {
            cur_start = next_start;
            hint_end = if tracker.next_ilvu_size > 0 {
                (next_start + tracker.next_ilvu_size - 1).min(cell_last)
            } else {
                cell_last
            };
        } else {
            // No valid next ILVU pointer (either last ILVU or scratched NAV pack); stop cell cleanly.
            break;
        }
    }

    Ok(())
}

/// Read and copy VTS-relative sectors starting at `start_sector` up to `max_end_sector` (or
/// `ilvu.ilvu_end` when tracking an ILVU). Returns the last sector processed.
#[allow(clippy::too_many_arguments)]
fn copy_sector_run(
    start_sector: u64,
    max_end_sector: u64,
    cell: &PlannedCell,
    vob_map: &VtsVobMap,
    enabled_substreams: &[u8],
    source: &mut dyn SectorReader,
    out: &mut dyn Write,
    subs: &mut Option<&mut dyn SubtitleSink>,
    clock: &mut ClockState,
    stats: &mut CopyStats,
    progress: &mut ProgressTracker<'_>,
    sink: &dyn EventSink,
    cancel: &CancelToken,
    batch_buf: &mut [u8],
    mut ilvu: Option<&mut IlvuTracker>,
) -> Result<u64> {
    let mut cur = start_sector;
    let mut last_done = start_sector.saturating_sub(1);

    loop {
        let stop_at = ilvu
            .as_deref()
            .and_then(|t| t.ilvu_end)
            .map(|e| e.min(max_end_sector))
            .unwrap_or(max_end_sector);
        if cur > stop_at {
            break;
        }
        cancel.check()?;

        let Some((disc_lba, extent_avail)) = vob_map.resolve(cur) else {
            return Err(Error::malformed(format!(
                "VTS sector {cur} lies outside VOB extent map"
            )));
        };

        let remaining = stop_at - cur + 1;
        let batch_n = (remaining.min(extent_avail).min(BATCH_SECTORS as u64)) as usize;
        let slice = &mut batch_buf[..batch_n * SECTOR];

        match source.read_sectors(disc_lba, slice) {
            Ok(()) => {
                stats.presence.saw(disc_lba);
                for i in 0..batch_n {
                    let vts_sec = cur + i as u64;
                    let abs_lba = disc_lba + i as u64;

                    // When an ILVU's NAV pack shrinks `ilvu_end` mid-batch, stop right at the boundary.
                    if let Some(ref tracker) = ilvu
                        && let Some(end) = tracker.ilvu_end
                        && vts_sec > end
                    {
                        return Ok(last_done);
                    }

                    let mut pack = [0u8; SECTOR];
                    pack.copy_from_slice(&slice[i * SECTOR..(i + 1) * SECTOR]);
                    stats.sectors_read += 1;

                    process_pack(
                        vts_sec,
                        &mut pack,
                        cell,
                        enabled_substreams,
                        out,
                        subs,
                        clock,
                        stats,
                        ilvu.as_deref_mut(),
                    )?;
                    last_done = vts_sec;
                    progress.advance(SECTOR as u64, abs_lba);
                }
                cur += batch_n as u64;
            }
            Err(e @ (Error::Cancelled | Error::NoDisc | Error::Protected { .. })) => return Err(e),
            Err(_) => {
                // Without a disc every sector looks bad, and the rest of the film would become padding.
                stats.presence.check_reader(source)?;
                let bad_before = stats.bad_sectors;
                // Fall back to sector-by-sector reads with retries so one bad sector never drops a 64-sector batch.
                for i in 0..batch_n {
                    cancel.check()?;
                    let vts_sec = cur + i as u64;
                    let abs_lba = disc_lba + i as u64;

                    if let Some(ref tracker) = ilvu
                        && let Some(end) = tracker.ilvu_end
                        && vts_sec > end
                    {
                        return Ok(last_done);
                    }

                    let mut pack = [0u8; SECTOR];
                    match read_single_sector_with_retry(source, abs_lba, &mut pack, cancel)? {
                        SingleRead::Clean => {
                            stats.presence.saw(abs_lba);
                            stats.sectors_read += 1;
                            process_pack(
                                vts_sec,
                                &mut pack,
                                cell,
                                enabled_substreams,
                                out,
                                subs,
                                clock,
                                stats,
                                ilvu.as_deref_mut(),
                            )?;
                        }
                        SingleRead::Recovered => {
                            stats.presence.saw(abs_lba);
                            stats.sectors_read += 1;
                            stats.recovered_sectors += 1;
                            sink.send(Event::SectorIssue {
                                lba: abs_lba,
                                count: 1,
                                recovered: true,
                            });
                            process_pack(
                                vts_sec,
                                &mut pack,
                                cell,
                                enabled_substreams,
                                out,
                                subs,
                                clock,
                                stats,
                                ilvu.as_deref_mut(),
                            )?;
                        }
                        SingleRead::Unreadable => {
                            stats.bad_sectors += 1;
                            stats.padding_packs += 1;
                            sink.send(Event::SectorIssue {
                                lba: abs_lba,
                                count: 1,
                                recovered: false,
                            });
                            let pad =
                                make_padding_pack(clock.last_out_scr.0, clock.last_out_scr.1);
                            out.write_all(&pad)?;
                            stats.bytes_written += SECTOR as u64;
                        }
                    }
                    last_done = vts_sec;
                    progress.advance(SECTOR as u64, abs_lba);
                }
                if stats.bad_sectors > bad_before {
                    stats.presence.check_reader(source)?;
                }
                cur += batch_n as u64;
            }
        }
    }

    Ok(last_done)
}

#[allow(clippy::too_many_arguments)]
fn process_pack(
    vts_sector: u64,
    pack: &mut [u8; SECTOR],
    cell: &PlannedCell,
    enabled_substreams: &[u8],
    out: &mut dyn Write,
    subs: &mut Option<&mut dyn SubtitleSink>,
    clock: &mut ClockState,
    stats: &mut CopyStats,
    ilvu: Option<&mut IlvuTracker>,
) -> Result<()> {
    if let Some(nav) = parse_nav_pack(pack) {
        clock.on_nav_pack(&nav, cell);
        stats.nav_packs_dropped += 1;

        if let Some(tracker) = ilvu {
            // Update ILVU bounds and next-ILVU jump from DSI sml_pbi.
            if nav.ilvu_ea != 0 {
                let end = vts_sector.saturating_add(u64::from(nav.ilvu_ea));
                if end <= u64::from(cell.last_sector) {
                    tracker.ilvu_end = Some(end);
                }
            }
            if nav.ilvu_sa != 0 && nav.ilvu_sa != u32::MAX {
                tracker.next_ilvu_start = Some(vts_sector.saturating_add(u64::from(nav.ilvu_sa)));
                tracker.next_ilvu_size = u64::from(nav.next_ilvu_size);
                tracker.reached_final_ilvu = false;
            } else if nav.is_ilvu_end() {
                tracker.next_ilvu_start = None;
                tracker.reached_final_ilvu = true;
            }
        }
        return Ok(());
    }

    let info = rewrite_pack_timestamps(pack, clock.delta)?;
    if info.scr_base.is_none() {
        // Non-MPEG-2 sector (e.g. all-zero RipGuard/ARccOS dummy sector): drop it rather than
        // writing raw garbage bytes into the MPEG-2 program stream. It is counted, as an image of
        // a damaged disc has zeros where sectors could not be read.
        stats.dropped_sectors += 1;
        return Ok(());
    }
    clock.ensure_initialized_from_data(
        info.first_pts,
        info.scr_base.map(|b| (b, info.scr_ext)),
    );
    if let Some(scr) = info.scr_base {
        clock.last_out_scr = (scr, info.scr_ext);
    }

    out.write_all(pack)?;
    stats.bytes_written += SECTOR as u64;

    if let (Some(sub_sink), Some(subp)) = (subs.as_deref_mut(), info.subpicture) {
        let enabled =
            enabled_substreams.is_empty() || enabled_substreams.contains(&subp.substream_id);
        if enabled {
            let (rebased_pack, rebased_pts) = rebase_subpicture_pack(pack, clock.base_ptm);
            let pts = subp.pts_90k.map(|_| rebased_pts.unwrap_or(0));
            sub_sink.push_pack(subp.substream_id, pts, &rebased_pack)?;
        }
    }

    Ok(())
}

enum SingleRead {
    Clean,
    Recovered,
    Unreadable,
}

fn read_single_sector_with_retry(
    source: &mut dyn SectorReader,
    lba: u64,
    pack: &mut [u8; SECTOR],
    cancel: &CancelToken,
) -> Result<SingleRead> {
    for attempt in 0..MAX_SECTOR_RETRIES {
        cancel.check()?;
        match source.read_sectors(lba, pack) {
            Ok(()) => {
                return Ok(if attempt == 0 {
                    SingleRead::Clean
                } else {
                    SingleRead::Recovered
                });
            }
            Err(e @ (Error::Cancelled | Error::NoDisc | Error::Protected { .. })) => return Err(e),
            Err(_) => {}
        }
    }
    Ok(SingleRead::Unreadable)
}

fn estimate_total_bytes(cells: &[PlannedCell], angles: u8) -> u64 {
    let divisor = u64::from(angles.max(1));
    let mut sectors = 0u64;
    for c in cells {
        let span = u64::from(c.last_sector)
            .saturating_sub(u64::from(c.first_sector))
            .saturating_add(1);
        if c.interleaved && divisor > 1 {
            sectors = sectors.saturating_add(span / divisor);
        } else {
            sectors = sectors.saturating_add(span);
        }
    }
    sectors.saturating_mul(SECTOR as u64)
}

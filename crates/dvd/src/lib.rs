//! DVD-Video structure scanning, continuous-clock title copying, VobSub extraction and `libdvdcss` access.

pub mod copy;
pub mod css;
pub mod ifo;
pub mod mpeg;
pub mod reader;
pub mod vobsub;

#[cfg(test)]
mod tests;

pub use copy::CopyStats;
pub use css::{CssReader, css_available, open_css};
pub use vobsub::{SubpictureInfo, SubtitleSink, VobSubWriter};

use copy::{PlannedCell, TitlePlan, copy_title_impl, select_cells_for_angle};
use ifo::{
    AspectRatio, Pgc, TtSrp, VideoAttr, Vtsi, audio_code_ext_info, join_video_ts, parse_vmgi,
    parse_vtsi, read_ifo_with_bup, subp_code_ext_info,
};
use mrr_core::{
    CancelToken, DiscFs, Error, EventSink, Result, SECTOR, SectorReader, Stream, StreamKind, Title,
};
use css::VobRange;
use reader::{FolderSectorReader, VirtualFileRegion, VtsVobMap, build_vts_vob_map};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::time::Duration;

/// Scanned DVD-Video disc structure.
#[derive(Clone, Debug)]
pub struct DvdScan {
    pub titles: Vec<Title>,
    plans: HashMap<u32, TitlePlan>,
    vob_maps: HashMap<u8, VtsVobMap>,
    virtual_regions: Vec<VirtualFileRegion>,
    /// Where the VOB files lie, menus included: only these are ever scrambled. Empty for a folder.
    pub(crate) vob_ranges: Vec<VobRange>,
}

impl DvdScan {
    /// Copy title `id` (angle 1) as a single continuous-clock MPEG-2 program stream into `out`.
    pub fn copy_title(
        &self,
        id: u32,
        source: &mut dyn SectorReader,
        out: &mut dyn Write,
        subs: Option<&mut dyn SubtitleSink>,
        sink: &dyn EventSink,
        cancel: &CancelToken,
    ) -> Result<CopyStats> {
        self.copy_title_angle(id, 1, source, out, subs, sink, cancel)
    }

    /// Copy title `id` using a specific 1-based `angle` (clamped to available angles).
    #[allow(clippy::too_many_arguments)]
    pub fn copy_title_angle(
        &self,
        id: u32,
        angle: u8,
        source: &mut dyn SectorReader,
        out: &mut dyn Write,
        subs: Option<&mut dyn SubtitleSink>,
        sink: &dyn EventSink,
        cancel: &CancelToken,
    ) -> Result<CopyStats> {
        let plan = self
            .plans
            .get(&id)
            .ok_or_else(|| Error::NotFound(format!("DVD title {id}")))?;
        let vob_map = self
            .vob_maps
            .get(&plan.vts_nr)
            .ok_or_else(|| Error::NotFound(format!("VTS {:02} VOB files", plan.vts_nr)))?;

        copy_title_impl(plan, vob_map, angle.max(1), source, out, subs, sink, cancel)
    }
}

/// Present a `VIDEO_TS` folder (`DiscFs`) in the virtual LBAs recorded by [`scan`].
pub fn folder_reader(fs: Box<dyn DiscFs>, scan: &DvdScan) -> Result<Box<dyn SectorReader>> {
    Ok(Box::new(FolderSectorReader::new(
        fs,
        scan.virtual_regions.clone(),
    )))
}

/// Scan a DVD-Video filesystem (`DiscFs`) and produce core [`Title`] records and copy plans.
pub fn scan(fs: &mut dyn DiscFs) -> Result<DvdScan> {
    let prefix = detect_video_ts_prefix(fs)?;
    let vmgi = read_ifo_with_bup(fs, &prefix, "VIDEO_TS", parse_vmgi)?;

    let mut vtsi_cache: HashMap<u8, Option<Vtsi>> = HashMap::new();
    let mut vob_maps: HashMap<u8, VtsVobMap> = HashMap::new();
    let mut virtual_regions: Vec<VirtualFileRegion> = Vec::new();
    let mut next_virtual_lba = 0u64;

    let mut titles = Vec::new();
    let mut plans = HashMap::new();

    for srp in &vmgi.titles {
        let vts_nr = srp.title_set_nr;
        if vts_nr == 0 || u16::from(vts_nr) > vmgi.nr_of_title_sets {
            log::warn!(
                "skipping title {}: invalid VTS number {vts_nr}",
                srp.title_nr
            );
            continue;
        }

        if let std::collections::hash_map::Entry::Vacant(entry) = vtsi_cache.entry(vts_nr) {
            let stem = format!("VTS_{vts_nr:02}_0");
            let parsed = match read_ifo_with_bup(fs, &prefix, &stem, parse_vtsi) {
                Ok(vtsi) => Some(vtsi),
                Err(e) => {
                    log::warn!("skipping VTS {vts_nr:02}: failed to parse IFO/BUP: {e}");
                    None
                }
            };
            entry.insert(parsed);

            let vob_map = build_vts_vob_map(
                fs,
                &prefix,
                vts_nr,
                &mut next_virtual_lba,
                &mut virtual_regions,
            )?;
            vob_maps.insert(vts_nr, vob_map);
        }

        let Some(vtsi) = vtsi_cache.get(&vts_nr).and_then(Option::as_ref) else {
            continue;
        };
        let Some(vob_map) = vob_maps.get(&vts_nr) else {
            continue;
        };
        if vob_map.total_sectors == 0 {
            log::warn!(
                "skipping title {}: VTS {vts_nr:02} has no title VOB sectors",
                srp.title_nr
            );
            continue;
        }

        if let Some((title, plan)) = build_title(srp, vtsi, vob_map) {
            plans.insert(title.id, plan);
            titles.push(title);
        }
    }

    Ok(DvdScan {
        titles,
        plans,
        vob_maps,
        virtual_regions,
        vob_ranges: vob_ranges(fs, &prefix),
    })
}

fn vob_ranges(fs: &mut dyn DiscFs, prefix: &str) -> Vec<VobRange> {
    let mut ranges = Vec::new();
    for entry in fs.list(prefix).unwrap_or_default() {
        if !entry.name.to_ascii_uppercase().ends_with(".VOB") {
            continue;
        }
        let Ok(Some(extents)) = fs.extents(&join_video_ts(prefix, &entry.name)) else { continue };
        let extents: Vec<_> = extents.into_iter().filter(|e| e.bytes > 0).collect();
        let Some(key) = extents.first().map(|e| e.lba) else { continue };
        ranges.extend(extents.iter().map(|e| VobRange { start: e.lba, end: e.lba + e.bytes.div_ceil(SECTOR as u64), key }));
    }
    without_overlaps(ranges)
}

/// Some discs list decoy files that lie inside others; each sector belongs to the first file that has it.
fn without_overlaps(mut ranges: Vec<VobRange>) -> Vec<VobRange> {
    ranges.sort_unstable_by_key(|r| (r.start, std::cmp::Reverse(r.end)));
    let mut end = 0;
    ranges.retain_mut(|r| {
        r.start = r.start.max(end);
        end = end.max(r.end);
        r.start < r.end
    });
    ranges
}

fn detect_video_ts_prefix(fs: &mut dyn DiscFs) -> Result<String> {
    if fs.exists("VIDEO_TS/VIDEO_TS.IFO") || fs.exists("VIDEO_TS/VIDEO_TS.BUP") {
        return Ok("VIDEO_TS".to_owned());
    }
    if fs.exists("VIDEO_TS.IFO") || fs.exists("VIDEO_TS.BUP") {
        return Ok(String::new());
    }
    Err(Error::NotFound(join_video_ts("VIDEO_TS", "VIDEO_TS.IFO")))
}

fn build_title(srp: &TtSrp, vtsi: &Vtsi, vob_map: &VtsVobMap) -> Option<(Title, TitlePlan)> {
    let vts_ttn = srp.vts_ttn;
    if vts_ttn == 0 {
        log::warn!("skipping title {}: vts_ttn is 0", srp.title_nr);
        return None;
    }

    let ptt_entries = vtsi
        .ptt_srpt
        .get(usize::from(vts_ttn - 1))
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    // Resolve the ordered sequence of 1-based PGC numbers belonging to this title.
    let pgc_numbers = resolve_title_pgcs(srp, vtsi, ptt_entries);
    if pgc_numbers.is_empty() {
        log::warn!(
            "skipping title {}: no valid PGC in VTS {:02}",
            srp.title_nr,
            srp.title_set_nr
        );
        return None;
    }

    let mut all_cells = Vec::new();
    let mut left_out = Vec::new();
    let all_ptts: Vec<&[ifo::PttEntry]> = vtsi.ptt_srpt.iter().map(Vec::as_slice).collect();
    for &pgcn in &pgc_numbers {
        let Some(entry) = vtsi.pgcs.get(usize::from(pgcn - 1)) else {
            continue;
        };
        let (cells, skipped) = resolve_pgc_cells(pgcn, &entry.pgc, &all_ptts);
        all_cells.extend(cells);
        left_out.extend(skipped.into_iter().map(|cell| format!("{pgcn}/{cell}")));
    }
    if !left_out.is_empty() {
        log::info!("title {}: cells no player reaches (PGC/cell): {}", srp.title_nr, left_out.join(", "));
    }

    let selected_cells = select_cells_for_angle(&all_cells, 1);
    if selected_cells.is_empty() {
        log::warn!("skipping title {}: zero cells", srp.title_nr);
        return None;
    }

    // Reject nonsense titles whose cells are inverted or point past the VOBs.
    for cell in &selected_cells {
        if cell.first_sector > cell.last_sector
            || u64::from(cell.last_sector) >= vob_map.total_sectors
        {
            log::warn!(
                "skipping title {}: cell sectors {}..={} outside VTS {:02} VOBs ({} sectors)",
                srp.title_nr,
                cell.first_sector,
                cell.last_sector,
                srp.title_set_nr,
                vob_map.total_sectors
            );
            return None;
        }
    }

    // Build cell start time map (mapping every cell in an angle block to the block's start time).
    let (total_duration, cell_start_times) = compute_cell_timeline(&all_cells);

    // Compute chapter start times from PTTs.
    let mut chapters = Vec::new();
    for ptt in ptt_entries {
        if ptt.pgcn == 0 || ptt.pgn == 0 {
            continue;
        }
        let Some(pgc_srp) = vtsi.pgcs.get(usize::from(ptt.pgcn - 1)) else {
            continue;
        };
        let Some(&entry_cell) = pgc_srp.pgc.program_map.get(usize::from(ptt.pgn - 1)) else {
            continue;
        };
        // If the chapter begins with a decoy, what plays first is the next cell.
        let played = (entry_cell..=pgc_srp.pgc.cells.len() as u8).find_map(|cell| cell_start_times.get(&(ptt.pgcn, cell)));
        if let Some(&start) = played
            && (chapters.last() != Some(&start) || cell_start_times.contains_key(&(ptt.pgcn, entry_cell)))
        {
            chapters.push(start);
        }
    }
    if chapters.is_empty() {
        chapters.push(Duration::ZERO);
    }

    // Compute segments string ("vob/cell,..."), total bytes, and disc LBA regions.
    let angles = detect_angle_count(srp.nr_of_angles, &all_cells);
    let mut segments = Vec::with_capacity(selected_cells.len());
    let mut regions: Vec<(u64, u64)> = Vec::new();
    let mut total_sectors = 0u64;

    for cell in &selected_cells {
        segments.push(format!("{}/{}", cell.vob_id, cell.cell_id));
        let span = u64::from(cell.last_sector) - u64::from(cell.first_sector) + 1;
        if cell.interleaved && angles > 1 {
            total_sectors += span / u64::from(angles);
        } else {
            total_sectors += span;
        }
        for (lba, count) in
            vob_map.sector_range_to_lbas(u64::from(cell.first_sector), u64::from(cell.last_sector))
        {
            if let Some(last) = regions.last_mut()
                && last.1 == lba
            {
                last.1 += count;
            } else {
                regions.push((lba, lba + count));
            }
        }
    }

    let first_pgc = &vtsi.pgcs[usize::from(pgc_numbers[0] - 1)].pgc;
    let (streams, subpictures) = build_streams(vtsi, first_pgc, &pgc_numbers);

    let origin = if pgc_numbers.len() == 1 {
        format!("VTS {:02}, PGC {}", srp.title_set_nr, pgc_numbers[0])
    } else {
        let list: Vec<String> = pgc_numbers.iter().map(u16::to_string).collect();
        format!("VTS {:02}, PGCs {}", srp.title_set_nr, list.join(","))
    };

    let title = Title {
        id: srp.title_nr,
        name: format!("Title {}", srp.title_nr),
        origin,
        duration: total_duration,
        bytes: total_sectors * SECTOR as u64,
        chapters,
        streams,
        segments: segments.join(","),
        angle: 1,
        angles,
        main: false,
        reason: String::new(),
        duplicate_of: None,
        regions,
    };

    let plan = TitlePlan {
        title_id: srp.title_nr,
        vts_nr: srp.title_set_nr,
        angles,
        all_cells,
        left_out,
        subpictures,
    };

    Some((title, plan))
}

fn resolve_title_pgcs(srp: &TtSrp, vtsi: &Vtsi, ptts: &[ifo::PttEntry]) -> Vec<u16> {
    let mut pgcs = Vec::new();
    let mut seen = HashSet::new();

    for ptt in ptts {
        let pgcn = ptt.pgcn;
        if pgcn >= 1 && usize::from(pgcn) <= vtsi.pgcs.len() && seen.insert(pgcn) {
            pgcs.push(pgcn);
        }
    }

    if pgcs.is_empty() {
        // Fall back to the entry PGC matching `vts_ttn` in VTS_PGCIT.
        if let Some((idx, _)) = vtsi
            .pgcs
            .iter()
            .enumerate()
            .find(|(_, p)| p.is_entry() && p.vts_ttn() == srp.vts_ttn)
        {
            let pgcn = (idx + 1) as u16;
            seen.insert(pgcn);
            pgcs.push(pgcn);
        }
    }

    // For multi-PGC titles where only the first PGC appears in PTTs, follow `next_pgc_nr` links
    // belonging to the same `vts_ttn` without looping.
    if srp.multi_pgc && !pgcs.is_empty() {
        loop {
            let last_pgcn = *pgcs.last().expect("non-empty");
            let next = vtsi.pgcs[usize::from(last_pgcn - 1)].pgc.next_pgc_nr;
            if next == 0 || usize::from(next) > vtsi.pgcs.len() || seen.contains(&next) {
                break;
            }
            let next_srp = &vtsi.pgcs[usize::from(next - 1)];
            if next_srp.vts_ttn() != srp.vts_ttn && next_srp.vts_ttn() != 0 {
                break;
            }
            seen.insert(next);
            pgcs.push(next);
        }
    }

    pgcs
}

/// Where a DVD-Video VM instruction leads inside its own PGC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CellLink {
    /// Proceed to the next cell sequentially (`LinkNextC`).
    Next,
    /// Jump to a 1-based cell number within the same PGC (`LinkCN`, `LinkPGN`, `LinkNextPG`, `LinkPTT`).
    JumpCell(usize),
    /// End playback of this PGC (`LinkTailPGC`), which runs its post-commands.
    EndPgc,
}

/// Decode an intra-PGC Link instruction and whether it is always taken (it has no compare condition).
///
/// Structural copy protection (Disney RipGuard, Sony ARccOS) embeds unplayed dummy/bad-sector
/// cells in a PGC and places unconditional `LinkCN` / `LinkPGN` / `LinkNextPG` / `LinkTailPGC`
/// cell or pre-commands to steer DVD players around them.
fn decode_cell_link(
    cmd: [u8; 8],
    current_cell_1based: usize,
    pgcn: u16,
    program_map: &[u8],
    ptts: &[&[ifo::PttEntry]],
) -> Option<(CellLink, bool)> {
    // Link (`0x20`) and Set+Link (`0x4x`..=`0x7x`) say what to link to in byte 1; the types above
    // combine Set, Compare and a sub-instruction, which is taken only if the comparison holds.
    let (kind, always) = match cmd[0] >> 5 {
        1 if cmd[0] & 0x10 == 0 => (cmd[1] & 0x0F, cmd[0] == 0x20 && cmd[1] & 0xF0 == 0),
        2 | 3 => (cmd[1] & 0x0F, cmd[1] & 0xF0 == 0),
        4..=6 => (0x01, false),
        _ => return None,
    };
    let program_cell = |pgn: usize| {
        let cell = usize::from(*program_map.get(pgn.checked_sub(1)?)?);
        (cell > 0).then_some(CellLink::JumpCell(cell))
    };
    let link = match kind {
        // LinkSIns (sub-instruction in low 5 bits of byte 7).
        0x01 => match cmd[7] & 0x1F {
            0x02 => CellLink::Next,
            0x06 => {
                // LinkNextPG: jump to the entry cell of the program after the current cell's program.
                let cur_pg = program_map
                    .iter()
                    .rposition(|&entry| usize::from(entry) <= current_cell_1based)?;
                program_cell(cur_pg + 2)?
            }
            0x0D => CellLink::EndPgc,
            _ => return None,
        },
        // LinkPTT (10-bit 1-based chapter index in bytes 6..8). When titles share the PGC it depends
        // on the one that plays, so it only counts as certain if all of them agree.
        0x05 => {
            let ptt_nr = (usize::from(cmd[6] & 0x03) << 8) | usize::from(cmd[7]);
            let mut targets = ptts.iter().filter_map(|list| {
                let ptt = list.get(ptt_nr.checked_sub(1)?)?;
                (ptt.pgcn == pgcn).then(|| program_cell(usize::from(ptt.pgn)))?
            });
            let first = targets.next()?;
            if targets.any(|other| other != first) {
                return None;
            }
            first
        }
        // LinkPGN (7-bit 1-based program number in byte 7).
        0x06 => program_cell(usize::from(cmd[7] & 0x7F))?,
        // LinkCN (8-bit 1-based cell number in byte 7).
        0x07 if cmd[7] > 0 => CellLink::JumpCell(usize::from(cmd[7])),
        _ => return None,
    };
    Some((link, always))
}

/// The 0-based cells at which playback of a PGC can begin: where its pre-commands lead, the
/// chapters that menus and other titles can jump to, and where its post-commands lead back to.
/// `ptts` are the chapters of every title in the title set.
fn pgc_entry_cells(pgcn: u16, pgc: &Pgc, ptts: &[&[ifo::PttEntry]]) -> Vec<usize> {
    let link = |cmd: [u8; 8]| match decode_cell_link(cmd, 0, pgcn, &pgc.program_map, ptts) {
        Some((CellLink::JumpCell(cell), always)) if (1..=pgc.cells.len()).contains(&cell) => Some((cell - 1, always)),
        _ => None,
    };
    let mut entries = Vec::new();
    let mut understood = true;
    let mut always_jumps = false;
    for &cmd in &pgc.pre_commands {
        if let Some((cell, always)) = link(cmd) {
            entries.push(cell);
            if always && understood {
                always_jumps = true;
                break;
            }
            understood = false;
            continue;
        }
        // Pure unconditional NOP or Set instructions change nothing about where playback begins.
        let benign_nop = cmd[0] == 0x00 && cmd[1] == 0x00;
        let benign_set = matches!(cmd[0], 0x41..=0x46 | 0x51..=0x56 | 0x61..=0x6A | 0x71..=0x7A)
            && cmd[1] == 0x00;
        understood &= benign_nop || benign_set;
    }
    if !always_jumps {
        entries.push(0);
    }
    for ptt in ptts.iter().copied().flatten().filter(|ptt| ptt.pgcn == pgcn) {
        // The first chapter is where the title begins, which is up to the pre-commands.
        if ptt.pgn == 1 && always_jumps {
            continue;
        }
        if let Some(&cell) = ptt.pgn.checked_sub(1).and_then(|p| pgc.program_map.get(usize::from(p))) {
            entries.extend(usize::from(cell).checked_sub(1));
        }
    }
    entries.extend(pgc.post_commands.iter().filter_map(|&cmd| link(cmd)).map(|(cell, _)| cell));
    entries
}

/// The cells of `pgc` in order, without those a player cannot reach: unplayed RipGuard / ARccOS
/// decoys that commands always jump over. A cell stays whenever any entry, or any condition, can
/// lead to it. Angle blocks stay whole for angle selection. Also returns the 1-based numbers of
/// the cells left out.
fn resolve_pgc_cells(pgcn: u16, pgc: &Pgc, ptts: &[&[ifo::PttEntry]]) -> (Vec<PlannedCell>, Vec<usize>) {
    let make_cell = |idx: usize| -> PlannedCell {
        let cell = &pgc.cells[idx];
        let pos = pgc.cell_positions.get(idx);
        PlannedCell {
            pgcn,
            cell_index_1based: (idx + 1) as u8,
            block_mode: cell.block_mode,
            block_type: cell.block_type,
            interleaved: cell.interleaved,
            stc_discontinuity: cell.stc_discontinuity,
            first_sector: cell.first_sector,
            first_ilvu_end_sector: cell.first_ilvu_end_sector,
            last_sector: cell.last_sector,
            vob_id: pos.map_or(0, |p| p.vob_id),
            cell_id: pos.map_or(0, |p| p.cell_id),
            playback_time: cell.playback_time,
        }
    };
    let n = pgc.cells.len();
    let in_angle_block = |idx: usize| pgc.cells[idx].block_type == 1;
    // The cell alone, or the whole angle block it belongs to.
    let unit = |idx: usize| {
        let mut start = idx;
        while start > 0 && in_angle_block(start) && pgc.cells[start].block_mode != 1 && in_angle_block(start - 1) && pgc.cells[start - 1].block_mode != 3 {
            start -= 1;
        }
        let mut end = start + 1;
        if in_angle_block(start) && pgc.cells[start].block_mode == 1 {
            while end < n && in_angle_block(end) && pgc.cells[end].block_mode != 1 {
                end += 1;
                if pgc.cells[end - 1].block_mode == 3 {
                    break;
                }
            }
        }
        start..end.max(idx + 1)
    };

    let mut reached = vec![false; n];
    let mut to_visit = pgc_entry_cells(pgcn, pgc, ptts);
    while let Some(idx) = to_visit.pop() {
        if idx >= n || reached[idx] {
            continue;
        }
        let unit = unit(idx);
        reached[unit.clone()].fill(true);
        for member in unit.clone() {
            let cmd = pgc.cells[member].cell_cmd_nr.checked_sub(1).and_then(|k| pgc.cell_commands.get(usize::from(k)));
            let link = cmd.and_then(|&cmd| decode_cell_link(cmd, member + 1, pgcn, &pgc.program_map, ptts));
            let goes_on = match link {
                Some((CellLink::JumpCell(target), always)) if target > unit.end && target <= n => {
                    to_visit.push(target - 1);
                    !always
                }
                Some((CellLink::EndPgc, always)) => !always,
                // Also after a jump back, such as to a menu's loop.
                _ => true,
            };
            if goes_on {
                to_visit.push(unit.end);
            }
        }
    }

    let (kept, left_out): (Vec<usize>, Vec<usize>) = (0..n).partition(|&idx| reached[idx]);
    (kept.into_iter().map(make_cell).collect(), left_out.into_iter().map(|idx| idx + 1).collect())
}

fn compute_cell_timeline(cells: &[PlannedCell]) -> (Duration, HashMap<(u16, u8), Duration>) {
    let mut start_map = HashMap::new();
    let mut elapsed = Duration::ZERO;
    let mut i = 0;

    while i < cells.len() {
        let c = &cells[i];
        if c.block_type == 1 && c.block_mode == 1 {
            let start = i;
            i += 1;
            while i < cells.len() && cells[i].block_type == 1 && cells[i].block_mode != 1 {
                let is_last = cells[i].block_mode == 3;
                i += 1;
                if is_last {
                    break;
                }
            }
            for member in &cells[start..i] {
                start_map.insert((member.pgcn, member.cell_index_1based), elapsed);
            }
            elapsed += cells[start].playback_time;
        } else if c.block_type == 1 && (c.block_mode == 2 || c.block_mode == 3) {
            i += 1;
        } else {
            start_map.insert((c.pgcn, c.cell_index_1based), elapsed);
            elapsed += c.playback_time;
            i += 1;
        }
    }

    (elapsed, start_map)
}

fn detect_angle_count(tt_angles: u8, cells: &[PlannedCell]) -> u8 {
    let mut max_block = 1u8;
    let mut i = 0;
    while i < cells.len() {
        if cells[i].block_type == 1 && cells[i].block_mode == 1 {
            let start = i;
            i += 1;
            while i < cells.len() && cells[i].block_type == 1 && cells[i].block_mode != 1 {
                let is_last = cells[i].block_mode == 3;
                i += 1;
                if is_last {
                    break;
                }
            }
            max_block = max_block.max((i - start) as u8);
        } else {
            i += 1;
        }
    }
    tt_angles.max(max_block).max(1)
}

fn build_streams(
    vtsi: &Vtsi,
    first_pgc: &Pgc,
    pgc_numbers: &[u16],
) -> (Vec<Stream>, Vec<SubpictureInfo>) {
    let mut streams = Vec::new();
    let mut subpictures = Vec::new();
    let v = &vtsi.video_attr;

    // Video stream (0xE0).
    let aspect = match v.aspect {
        AspectRatio::FourThree => "4:3",
        AspectRatio::SixteenNine => "16:9",
        AspectRatio::Other(_) => "",
    };
    streams.push(Stream {
        index: 0,
        kind: StreamKind::Video,
        id: 0xE0,
        codec: if v.mpeg_version == 0 {
            "MPEG-1".to_owned()
        } else {
            "MPEG-2".to_owned()
        },
        language: String::new(),
        width: v.width,
        height: v.height,
        frame_rate: v.format.frame_rate(),
        aspect: aspect.to_owned(),
        hdr: String::new(),
        channels: 0,
        layout: String::new(),
        sample_rate: 0,
        bits: 0,
        forced: false,
        commentary: false,
        default: true,
        derived: false,
        note: if v.letterboxed {
            "Letterboxed".to_owned()
        } else {
            String::new()
        },
    });

    // Enabled audio streams across the title's PGCs (preserving slot order 0..8).
    let mut audio_first = true;
    for (slot, attr) in vtsi.audio_attrs.iter().enumerate() {
        let ctrl = pgc_numbers
            .iter()
            .filter_map(|&n| vtsi.pgcs.get(usize::from(n - 1)))
            .map(|p| p.pgc.audio_control[slot])
            .find(|c| c.available);
        let Some(ctrl) = ctrl else {
            continue;
        };

        let vob_id = u32::from(attr.format.base_stream_id()) + u32::from(ctrl.stream_nr);
        let language = attr
            .lang_code
            .map(|c| {
                let s = std::str::from_utf8(&c).unwrap_or("");
                mrr_core::lang::to_639_2(s)
            })
            .unwrap_or_default();
        let (commentary, note) = audio_code_ext_info(attr.code_extension);

        let index = streams.len() as u32;
        streams.push(Stream {
            index,
            kind: StreamKind::Audio,
            id: vob_id,
            codec: attr.format.codec_name().to_owned(),
            language,
            width: 0,
            height: 0,
            frame_rate: 0.0,
            aspect: String::new(),
            hdr: String::new(),
            channels: attr.channels,
            layout: channel_layout(attr.channels).to_owned(),
            sample_rate: attr.sample_rate,
            bits: attr.bits,
            forced: false,
            commentary,
            default: audio_first,
            derived: false,
            note: note.to_owned(),
        });
        audio_first = false;
    }

    // Enabled subpicture streams (0x20..=0x3F), honoring 4:3 / 16:9 widescreen / letterbox mapping.
    let enabled_subps: Vec<(usize, ifo::SubpControl)> = vtsi
        .subp_attrs
        .iter()
        .enumerate()
        .filter_map(|(slot, _)| {
            let ctrl = pgc_numbers
                .iter()
                .filter_map(|&n| vtsi.pgcs.get(usize::from(n - 1)))
                .map(|p| p.pgc.subp_control[slot])
                .find(|c| c.available)?;
            Some((slot, ctrl))
        })
        .collect();

    let use_letterbox_fallback = v.aspect == AspectRatio::SixteenNine
        && enabled_subps.len() > 1
        && enabled_subps.iter().all(|(_, c)| c.id_wide == 0)
        && enabled_subps.iter().any(|(_, c)| c.id_letterbox != 0);

    for (slot, ctrl) in enabled_subps {
        let attr = &vtsi.subp_attrs[slot];
        let subp_nr = select_subp_nr(v, ctrl, use_letterbox_fallback);
        let substream_id = 0x20u8 + (subp_nr & 0x1F);
        let language = attr
            .lang_code
            .map(|c| {
                let s = std::str::from_utf8(&c).unwrap_or("");
                mrr_core::lang::to_639_2(s)
            })
            .unwrap_or_default();
        let (forced, commentary, note) = subp_code_ext_info(attr.code_extension);

        let index = streams.len() as u32;
        streams.push(Stream {
            index,
            kind: StreamKind::Subtitle,
            id: u32::from(substream_id),
            codec: "VobSub".to_owned(),
            language: language.clone(),
            width: 0,
            height: 0,
            frame_rate: 0.0,
            aspect: String::new(),
            hdr: String::new(),
            channels: 0,
            layout: String::new(),
            sample_rate: 0,
            bits: 0,
            forced,
            commentary,
            default: false,
            derived: false,
            note: note.to_owned(),
        });

        subpictures.push(SubpictureInfo {
            substream_id,
            stream_index: index,
            language,
            width: v.width,
            height: v.height,
            palette_rgb: first_pgc.palette_rgb,
            forced,
            note: note.to_owned(),
        });
    }

    (streams, subpictures)
}

fn select_subp_nr(video: &VideoAttr, ctrl: ifo::SubpControl, use_lb_fallback: bool) -> u8 {
    match video.aspect {
        AspectRatio::FourThree => ctrl.id_4_3,
        AspectRatio::SixteenNine => {
            if use_lb_fallback {
                ctrl.id_letterbox
            } else {
                ctrl.id_wide
            }
        }
        AspectRatio::Other(_) => ctrl.id_4_3,
    }
}

fn channel_layout(channels: u8) -> &'static str {
    match channels {
        1 => "Mono",
        2 => "Stereo",
        3 => "2.1",
        4 => "4.0",
        5 => "5.0",
        6 => "5.1",
        7 => "6.1",
        8 => "7.1",
        _ => "",
    }
}

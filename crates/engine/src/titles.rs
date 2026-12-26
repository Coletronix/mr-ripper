//! Disc title ranking (main feature, TV episodes, Play All, obfuscated decoy playlists, extras)
//! and volume-label cleaning.

use mrr_core::Title;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const MINOR_WORDS: &[&str] = &[
    "a", "an", "the", "and", "but", "or", "nor", "for", "so", "yet", "at", "by", "in", "of",
    "on", "to", "up", "as", "from", "into", "with",
];

const ROMAN_NUMERALS: &[&str] = &[
    "II", "III", "IV", "VI", "VII", "VIII", "IX", "XI", "XII", "XIII", "XIV", "XV",
];

const UPPERCASE_ACRONYMS: &[&str] = &["FBI", "CIA", "NASA", "NYC", "TV", "UK", "USA", "VIP", "VR"];

/// Turn a raw disc volume label like `"AVATAR_AANG_THE_LAST_AIRBENDER_DISC_1_16X9"` into a
/// readable title (`"Avatar Aang the Last Airbender"`).
pub fn clean_label(label: &str) -> String {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let raw_tokens = split_label_tokens(trimmed);
    if raw_tokens.is_empty() {
        return String::new();
    }

    let filtered = strip_noise_tokens(&raw_tokens);
    let words = if filtered.is_empty() { raw_tokens } else { filtered };

    let last_idx = words.len().saturating_sub(1);
    words
        .into_iter()
        .enumerate()
        .map(|(i, w)| format_title_word(&w, i == 0 || i == last_idx))
        .collect::<Vec<_>>()
        .join(" ")
}

fn split_label_tokens(label: &str) -> Vec<String> {
    let has_delims = label.chars().any(|c| matches!(c, '_' | '.' | '-' | ' ' | '\t'));
    let has_lower = label.chars().any(|c| c.is_lowercase());
    let has_upper = label.chars().any(|c| c.is_uppercase());

    if !has_delims && has_lower && has_upper {
        // Split camelCase / PascalCase labels like "TheDarkKnight".
        let mut tokens = Vec::new();
        let mut cur = String::new();
        let chars: Vec<char> = label.chars().collect();
        for (i, &c) in chars.iter().enumerate() {
            let prev = i.checked_sub(1).map(|j| chars[j]);
            let next = chars.get(i + 1).copied();
            let boundary = match prev {
                Some(p) if p.is_lowercase() && c.is_uppercase() => true,
                Some(p)
                    if p.is_uppercase()
                        && c.is_uppercase()
                        && next.is_some_and(|n| n.is_lowercase()) =>
                {
                    true
                }
                _ => false,
            };
            if boundary && !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            cur.push(c);
        }
        if !cur.is_empty() {
            tokens.push(cur);
        }
        return tokens;
    }

    label
        .split(['_', '.', '-', ' ', '\t', '/', '\\'])
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn strip_noise_tokens(tokens: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        let up = tokens[i].to_ascii_uppercase();
        let next_up = tokens.get(i + 1).map(|s| s.to_ascii_uppercase());
        let next2_up = tokens.get(i + 2).map(|s| s.to_ascii_uppercase());

        // Multi-token noise sequences: "DISC 1", "DISK 02", "SIDE A", "BLU RAY", "16 X 9", "4 X 3".
        if matches!(up.as_str(), "DISC" | "DISK" | "CD" | "DVD" | "BD" | "SIDE")
            && next_up
                .as_deref()
                .is_some_and(|n| is_digits(n) || matches!(n, "A" | "B"))
        {
            i += 2;
            continue;
        }
        if up == "BLU" && next_up.as_deref() == Some("RAY") {
            i += 2;
            continue;
        }
        if matches!(up.as_str(), "16" | "4")
            && next_up.as_deref() == Some("X")
            && matches!(next2_up.as_deref(), Some("9" | "3"))
        {
            i += 3;
            continue;
        }

        if is_single_noise_token(&up) {
            i += 1;
            continue;
        }

        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_single_noise_token(up: &str) -> bool {
    if matches!(
        up,
        "16X9"
            | "4X3"
            | "WS"
            | "FS"
            | "LBX"
            | "WIDESCREEN"
            | "FULLSCREEN"
            | "NTSC"
            | "PAL"
            | "BD"
            | "BDR"
            | "BDROM"
            | "BLURAY"
            | "DVD"
            | "UHD"
            | "4K"
            | "HDR"
            | "HDR10"
            | "AC3"
            | "DTS"
            | "R1"
            | "R2"
            | "R3"
            | "R4"
            | "R5"
            | "R6"
            | "USA"
            | "EUR"
            | "INTL"
            | "NA"
            | "DISC"
            | "DISK"
    ) {
        return true;
    }

    // D1, D02, DISC1, DISK2, DVD1, BD1, CD2, S1D1, S01D02.
    for prefix in ["DISC", "DISK", "DVD", "BD", "CD", "D"] {
        if let Some(rest) = up.strip_prefix(prefix)
            && is_digits(rest)
            && rest.len() <= 2
        {
            return true;
        }
    }
    if let Some(after_s) = up.strip_prefix('S')
        && let Some((season, disc)) = after_s.split_once('D')
        && is_digits(season)
        && is_digits(disc)
    {
        return true;
    }
    false
}

fn format_title_word(word: &str, edge: bool) -> String {
    let up = word.to_ascii_uppercase();
    if ROMAN_NUMERALS.contains(&up.as_str()) || UPPERCASE_ACRONYMS.contains(&up.as_str()) {
        return up;
    }
    let lower = word.to_lowercase();
    if !edge && MINOR_WORDS.contains(&lower.as_str()) {
        return lower;
    }
    let mut chars = lower.chars();
    match chars.next() {
        Some(first) => {
            let mut out = first.to_uppercase().to_string();
            out.push_str(chars.as_str());
            out
        }
        None => String::new(),
    }
}

/// Rank titles on a disc, filling `main`, `reason`, and `duplicate_of`.
///
/// Handles feature films with short extras, TV series discs with multiple episodes and a
/// combined "Play All" title, exact duplicates, alternate angles, and obfuscated decoy playlists.
pub fn rank(titles: &mut [Title]) {
    for t in titles.iter_mut() {
        t.main = false;
        t.reason.clear();
        t.duplicate_of = None;
    }

    if titles.is_empty() {
        return;
    }
    if titles.len() == 1 {
        titles[0].main = true;
        titles[0].reason = "Only title on disc".to_owned();
        return;
    }

    let seg_lists: Vec<Vec<String>> = titles.iter().map(|t| parse_segments(&t.segments)).collect();
    let seg_sets: Vec<HashSet<String>> = seg_lists
        .iter()
        .map(|list| list.iter().cloned().collect())
        .collect();

    // 1. Identify exact duplicates and alternate angles.
    let mut active = mark_duplicates_and_angles(titles, &seg_lists);
    if active.is_empty() {
        active = (0..titles.len()).collect();
    }

    if active.len() == 1 {
        let i = active[0];
        titles[i].main = true;
        titles[i].reason = "Only unique title on disc".to_owned();
        return;
    }

    // 2. Check for obfuscated decoy playlists (many feature-length playlists sharing segments in
    //    different orders).
    if let Some(obf_cluster) = detect_obfuscated_playlists(titles, &active, &seg_sets) {
        let best = pick_best_obfuscated(titles, &obf_cluster, &seg_lists);
        titles[best].main = true;
        titles[best].reason = format!(
            "Likely main feature (among {} similar playlists)",
            obf_cluster.len()
        );
        let cluster_set: HashSet<usize> = obf_cluster.iter().copied().collect();
        for &idx in &active {
            if idx == best {
                continue;
            }
            if cluster_set.contains(&idx) {
                titles[idx].reason = "Possible decoy playlist".to_owned();
            } else {
                titles[idx].reason = extra_label(titles[idx].duration);
            }
        }
        return;
    }

    // 3. Check for a TV / episodic disc (several disjoint titles of similar length, possibly
    //    accompanied by a "Play All" title composed of the same segments or total runtime).
    if let Some((episodes, play_all)) = detect_episodes_and_play_all(titles, &active, &seg_sets) {
        let total = episodes.len();
        let ep_set: HashSet<usize> = episodes.iter().copied().collect();
        let pa_set: HashSet<usize> = play_all.iter().copied().collect();

        for (pos, &idx) in episodes.iter().enumerate() {
            titles[idx].main = true;
            titles[idx].reason = format!("Episode ({} of {total}, similar length)", pos + 1);
        }
        for &idx in &play_all {
            titles[idx].reason = "Play All (combines episodes)".to_owned();
        }
        for &idx in &active {
            if !ep_set.contains(&idx) && !pa_set.contains(&idx) {
                titles[idx].reason = extra_label(titles[idx].duration);
            }
        }
        return;
    }

    // 4. Default: standard feature film with extras (and possible alternate cut).
    let winner = pick_main_feature(titles, &active);
    let max_chapters = active
        .iter()
        .map(|&i| titles[i].chapters.len())
        .max()
        .unwrap_or(0);

    titles[winner].main = true;
    titles[winner].reason =
        if titles[winner].chapters.len() > 1 && titles[winner].chapters.len() == max_chapters {
            "Longest title with the most chapters".to_owned()
        } else {
            "Longest title".to_owned()
        };

    let win_dur = titles[winner].duration.as_secs_f64();
    for &idx in &active {
        if idx == winner {
            continue;
        }
        let dur = titles[idx].duration.as_secs_f64();
        if win_dur > 0.0 && dur >= win_dur * 0.80 {
            let overlap = segment_overlap(&seg_sets[winner], &seg_sets[idx]);
            titles[idx].reason = if overlap >= 0.50 {
                "Alternate cut".to_owned()
            } else {
                "Secondary feature".to_owned()
            };
        } else {
            titles[idx].reason = extra_label(titles[idx].duration);
        }
    }
}

fn extra_label(duration: Duration) -> String {
    if duration < Duration::from_secs(5 * 60) {
        "Short extra".to_owned()
    } else {
        "Extra".to_owned()
    }
}

/// Parse a segment map like `"00055,00056,00057"` or `"1-4,8"` into canonical segment tokens.
fn parse_segments(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split([',', ';', ' ']).filter(|s| !s.is_empty()) {
        if let Some((a, b)) = part.split_once('-')
            && let (Ok(start), Ok(end)) = (a.parse::<u32>(), b.parse::<u32>())
            && start <= end
            && end - start <= 500
        {
            for n in start..=end {
                out.push(n.to_string());
            }
            continue;
        }
        let trimmed = part.trim_start_matches('0');
        if trimmed.is_empty() && part.contains('0') {
            out.push("0".to_owned());
        } else if part.bytes().all(|b| b.is_ascii_digit()) {
            out.push(trimmed.to_owned());
        } else {
            out.push(part.to_ascii_lowercase());
        }
    }
    out
}

fn segment_overlap(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.intersection(b).count();
    let denom = a.len().min(b.len());
    shared as f64 / denom as f64
}

fn mark_duplicates_and_angles(titles: &mut [Title], seg_lists: &[Vec<String>]) -> Vec<usize> {
    #[derive(Hash, PartialEq, Eq)]
    enum DupKey {
        Segments { segments: Vec<String>, angle: u8 },
        Regions { regions: Vec<(u64, u64)>, angle: u8 },
        Unique(usize),
    }

    let mut groups: HashMap<DupKey, Vec<usize>> = HashMap::new();
    for (idx, t) in titles.iter().enumerate() {
        let angle = if t.angle == 0 { 1 } else { t.angle };
        let key = if !seg_lists[idx].is_empty() {
            DupKey::Segments { segments: seg_lists[idx].clone(), angle }
        } else if !t.regions.is_empty() {
            DupKey::Regions { regions: t.regions.clone(), angle }
        } else {
            // Without segment maps or sector regions, distinct titles of the same length
            // (e.g. TV episodes across VTSs) cannot safely be collapsed as duplicates.
            DupKey::Unique(idx)
        };
        groups.entry(key).or_default().push(idx);
    }

    let mut is_dup = vec![false; titles.len()];
    for indices in groups.values() {
        if indices.len() <= 1 {
            continue;
        }
        // Choose canonical representative: more chapters, more streams, larger bytes, lower id.
        let rep = *indices
            .iter()
            .max_by(|&&a, &&b| {
                let ta = &titles[a];
                let tb = &titles[b];
                ta.chapters
                    .len()
                    .cmp(&tb.chapters.len())
                    .then_with(|| ta.streams.len().cmp(&tb.streams.len()))
                    .then_with(|| ta.bytes.cmp(&tb.bytes))
                    .then_with(|| tb.id.cmp(&ta.id))
            })
            .unwrap();
        let rep_id = titles[rep].id;
        for &idx in indices {
            if idx != rep {
                is_dup[idx] = true;
                titles[idx].duplicate_of = Some(rep_id);
                titles[idx].reason = format!("Duplicate of title {rep_id}");
            }
        }
    }

    let has_primary_angle = titles
        .iter()
        .enumerate()
        .any(|(i, t)| !is_dup[i] && t.angle <= 1);

    let mut active = Vec::new();
    for (i, t) in titles.iter_mut().enumerate() {
        if is_dup[i] {
            continue;
        }
        if has_primary_angle && t.angle > 1 {
            t.reason = format!("Alternate angle {}", t.angle);
            continue;
        }
        active.push(i);
    }
    active
}

/// Detect ScreenPass / Lionsgate-style playlist obfuscation: many feature-length titles with
/// different segment orders but high segment-set overlap.
fn detect_obfuscated_playlists(
    titles: &[Title],
    active: &[usize],
    seg_sets: &[HashSet<String>],
) -> Option<Vec<usize>> {
    let long: Vec<usize> = active
        .iter()
        .copied()
        .filter(|&i| titles[i].duration >= Duration::from_secs(45 * 60) && !seg_sets[i].is_empty())
        .collect();
    if long.len() < 4 {
        return None;
    }

    // Group long titles that are within ±15% duration of a seed and share >= 50% segments with it.
    let mut best_cluster: Vec<usize> = Vec::new();
    for &seed in &long {
        let seed_dur = titles[seed].duration.as_secs_f64();
        let cluster: Vec<usize> = long
            .iter()
            .copied()
            .filter(|&cand| {
                let d = titles[cand].duration.as_secs_f64();
                let dur_close = (d - seed_dur).abs() / seed_dur <= 0.15;
                dur_close && segment_overlap(&seg_sets[seed], &seg_sets[cand]) >= 0.50
            })
            .collect();
        if cluster.len() > best_cluster.len() {
            best_cluster = cluster;
        }
    }

    if best_cluster.len() >= 4 { Some(best_cluster) } else { None }
}

fn pick_best_obfuscated(titles: &[Title], cluster: &[usize], seg_lists: &[Vec<String>]) -> usize {
    let mut durs: Vec<u64> = cluster.iter().map(|&i| titles[i].duration.as_secs()).collect();
    durs.sort_unstable();
    let median_dur = durs[durs.len() / 2] as f64;

    *cluster
        .iter()
        .max_by(|&&a, &&b| {
            obfuscated_score(&titles[a], &seg_lists[a], median_dur)
                .total_cmp(&obfuscated_score(&titles[b], &seg_lists[b], median_dur))
                .then_with(|| titles[b].id.cmp(&titles[a].id))
        })
        .unwrap()
}

fn obfuscated_score(t: &Title, segs: &[String], median_dur: f64) -> f64 {
    let mut score = 0.0;

    // Explicit hint from MakeMKV Java BD-J / FPL_MainFeature.
    if t.origin.to_ascii_lowercase().contains("fpl_mainfeature")
        || t.name.to_ascii_lowercase().contains("fpl_mainfeature")
    {
        score += 1000.0;
    }

    // Standard Disney/studio main playlist number.
    if t.origin.eq_ignore_ascii_case("00800.mpls") {
        score += 25.0;
    }

    // Penalise repeated segments (common in decoys).
    let unique: HashSet<&String> = segs.iter().collect();
    let repeats = segs.len().saturating_sub(unique.len());
    score -= (repeats as f64) * 30.0;

    // Reward clean ascending numeric segment ordering.
    let nums: Vec<u32> = segs.iter().filter_map(|s| s.parse::<u32>().ok()).collect();
    if nums.len() >= 2 {
        let ascending = nums.windows(2).filter(|w| w[1] >= w[0]).count();
        score += (ascending as f64 / (nums.len() - 1) as f64) * 20.0;
    }

    // Chapters & streams.
    if t.chapters.len() > 1 {
        score += (t.chapters.len().min(40) as f64) * 0.5;
    }
    score += (t.streams.len().min(20) as f64) * 0.5;

    // Slight preference for duration close to cluster median.
    let diff = (t.duration.as_secs_f64() - median_dur).abs() / median_dur.max(1.0);
    score -= diff * 10.0;

    score
}

/// Detect TV episodes (disjoint titles of similar runtime) and any combined "Play All" title.
fn detect_episodes_and_play_all(
    titles: &[Title],
    active: &[usize],
    seg_sets: &[HashSet<String>],
) -> Option<(Vec<usize>, Vec<usize>)> {
    let min_ep = Duration::from_secs(10 * 60);
    let max_ep = Duration::from_secs(95 * 60);

    let candidates: Vec<usize> = active
        .iter()
        .copied()
        .filter(|&i| titles[i].duration >= min_ep && titles[i].duration <= max_ep)
        .collect();
    if candidates.len() < 2 {
        return None;
    }

    // Find the largest mutually-disjoint cluster of similar-duration titles (±20% of seed).
    let mut best_cluster: Vec<usize> = Vec::new();
    for &seed in &candidates {
        let seed_dur = titles[seed].duration.as_secs_f64();
        let mut cluster = vec![seed];
        for &cand in &candidates {
            if cand == seed {
                continue;
            }
            let d = titles[cand].duration.as_secs_f64();
            if (d - seed_dur).abs() / seed_dur > 0.20 {
                continue;
            }
            // Episodes should not share most of the same segments with each other.
            let overlaps_existing = cluster
                .iter()
                .any(|&m| segment_overlap(&seg_sets[m], &seg_sets[cand]) >= 0.30);
            if !overlaps_existing {
                cluster.push(cand);
            }
        }
        if cluster.len() > best_cluster.len()
            || (cluster.len() == best_cluster.len()
                && total_duration(titles, &cluster) > total_duration(titles, &best_cluster))
        {
            best_cluster = cluster;
        }
    }

    if best_cluster.len() < 2 {
        return None;
    }
    best_cluster.sort_by_key(|&i| titles[i].id);

    let ep_set: HashSet<usize> = best_cluster.iter().copied().collect();
    let ep_union: HashSet<String> = best_cluster
        .iter()
        .flat_map(|&i| seg_sets[i].iter().cloned())
        .collect();
    let sum_ep_secs: f64 = best_cluster
        .iter()
        .map(|&i| titles[i].duration.as_secs_f64())
        .sum();
    let median_ep_secs = {
        let mut d: Vec<f64> = best_cluster
            .iter()
            .map(|&i| titles[i].duration.as_secs_f64())
            .collect();
        d.sort_by(f64::total_cmp);
        d[d.len() / 2]
    };

    // Identify any "Play All" title that combines the episode segments (or matches total runtime).
    let mut play_all = Vec::new();
    let mut has_unrelated_longer_feature = false;
    for &idx in active {
        if ep_set.contains(&idx) {
            continue;
        }
        let dur = titles[idx].duration.as_secs_f64();
        if dur < median_ep_secs * 1.65 {
            continue;
        }

        let is_pa_by_segments = if !seg_sets[idx].is_empty() && !ep_union.is_empty() {
            let covered_episodes = best_cluster
                .iter()
                .filter(|&&ep| {
                    !seg_sets[ep].is_empty()
                        && segment_overlap(&seg_sets[ep], &seg_sets[idx]) >= 0.70
                })
                .count();
            covered_episodes >= 2
        } else {
            false
        };

        let is_pa_by_duration = {
            let close_to_sum = (dur - sum_ep_secs).abs() / sum_ep_secs.max(1.0) <= 0.10;
            let ep_chaps: usize = best_cluster.iter().map(|&e| titles[e].chapters.len()).sum();
            let chaps_ok =
                ep_chaps == 0 || titles[idx].chapters.len() + best_cluster.len() >= ep_chaps;
            close_to_sum && chaps_ok
        };

        if is_pa_by_segments || is_pa_by_duration {
            play_all.push(idx);
        } else if dur >= 60.0 * 60.0 && dur > median_ep_secs * 1.8 {
            // A separate, much longer feature film exists: the shorter titles are extras.
            has_unrelated_longer_feature = true;
        }
    }

    if has_unrelated_longer_feature {
        return None;
    }

    if best_cluster.len() >= 3 || (!play_all.is_empty() && best_cluster.len() >= 2) {
        Some((best_cluster, play_all))
    } else {
        None
    }
}

fn total_duration(titles: &[Title], indices: &[usize]) -> Duration {
    indices.iter().map(|&i| titles[i].duration).sum()
}

fn pick_main_feature(titles: &[Title], active: &[usize]) -> usize {
    let max_dur = active
        .iter()
        .map(|&i| titles[i].duration.as_secs_f64())
        .fold(0.0_f64, f64::max);
    let threshold = max_dur * 0.95;

    let top: Vec<usize> = active
        .iter()
        .copied()
        .filter(|&i| titles[i].duration.as_secs_f64() >= threshold)
        .collect();

    *top.iter()
        .max_by(|&&a, &&b| {
            let ta = &titles[a];
            let tb = &titles[b];
            ta.chapters
                .len()
                .cmp(&tb.chapters.len())
                .then_with(|| ta.streams.len().cmp(&tb.streams.len()))
                .then_with(|| ta.duration.cmp(&tb.duration))
                .then_with(|| ta.bytes.cmp(&tb.bytes))
                .then_with(|| {
                    ta.origin
                        .eq_ignore_ascii_case("00800.mpls")
                        .cmp(&tb.origin.eq_ignore_ascii_case("00800.mpls"))
                })
                .then_with(|| tb.id.cmp(&ta.id))
        })
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_title(id: u32, mins: u64, chapters: usize, segments: &str, origin: &str) -> Title {
        Title {
            id,
            name: format!("Title {id}"),
            origin: origin.to_owned(),
            duration: Duration::from_secs(mins * 60),
            bytes: mins * 100_000_000,
            chapters: (0..chapters)
                .map(|c| Duration::from_secs(c as u64 * 300))
                .collect(),
            segments: segments.to_owned(),
            ..Title::default()
        }
    }

    #[test]
    fn clean_label_formats_disc_names() {
        assert_eq!(
            clean_label("AVATAR_AANG_THE_LAST_AIRBENDER"),
            "Avatar Aang the Last Airbender"
        );
        assert_eq!(clean_label("THE_MATRIX_DISC_1_16X9_NTSC"), "The Matrix");
        assert_eq!(clean_label("STAR_WARS_EPISODE_IV_D1_WS"), "Star Wars Episode IV");
        assert_eq!(clean_label("LORD_OF_THE_RINGS_S01D02_BLURAY"), "Lord of the Rings");
        assert_eq!(clean_label("TheDarkKnight"), "The Dark Knight");
    }

    #[test]
    fn ranks_feature_film_and_short_extras() {
        let mut titles = vec![
            mk_title(0, 3, 1, "10", "00010.mpls"),
            mk_title(1, 128, 24, "1,2,3,4", "00800.mpls"),
            mk_title(2, 18, 4, "20,21", "00020.mpls"),
            mk_title(3, 128, 24, "1,2,3,4", "00801.mpls"), // exact duplicate of 1
        ];
        rank(&mut titles);

        assert!(!titles[0].main);
        assert_eq!(titles[0].reason, "Short extra");
        assert!(titles[1].main);
        assert!(titles[1].reason.contains("Longest"));
        assert!(!titles[2].main);
        assert_eq!(titles[2].reason, "Extra");
        assert!(!titles[3].main);
        assert_eq!(titles[3].duplicate_of, Some(1));
    }

    #[test]
    fn ranks_tv_disc_with_play_all_and_extras() {
        let mut titles = vec![
            // Play All combining episodes 1-4
            mk_title(
                0,
                176,
                24,
                "101,102,201,202,301,302,401,402",
                "00001.mpls",
            ),
            // Four 44-minute episodes
            mk_title(1, 43, 6, "101,102", "00010.mpls"),
            mk_title(2, 45, 6, "201,202", "00011.mpls"),
            mk_title(3, 44, 6, "301,302", "00012.mpls"),
            mk_title(4, 44, 6, "401,402", "00013.mpls"),
            // Short extra
            mk_title(5, 4, 1, "900", "00090.mpls"),
        ];
        rank(&mut titles);

        assert!(!titles[0].main, "Play All should not be marked main");
        assert!(titles[0].reason.contains("Play All"));
        for ep in &titles[1..=4] {
            assert!(ep.main, "episode {} should be marked main", ep.id);
            assert!(ep.reason.contains("Episode"));
        }
        assert!(!titles[5].main);
        assert_eq!(titles[5].reason, "Short extra");
    }

    #[test]
    fn ranks_obfuscated_decoy_playlists_without_treating_as_tv() {
        // 10 decoy playlists shuffling the same segments, plus 1 clean real playlist (00800.mpls).
        let mut titles = vec![
            mk_title(0, 114, 16, "501,502,503,504,505,506", "00800.mpls"),
            mk_title(1, 114, 16, "501,504,502,506,503,505", "00412.mpls"),
            mk_title(2, 115, 16, "501,505,503,502,504,506", "00523.mpls"),
            mk_title(3, 113, 16, "501,506,502,505,503,504", "00634.mpls"),
            mk_title(4, 114, 16, "501,503,506,502,505,504", "00745.mpls"),
            mk_title(5, 114, 16, "501,502,505,504,503,506", "00856.mpls"),
            mk_title(6, 2, 1, "999", "00999.mpls"),
        ];
        rank(&mut titles);

        let main_ids: Vec<u32> = titles.iter().filter(|t| t.main).map(|t| t.id).collect();
        assert_eq!(main_ids, vec![0], "only the cleanest feature playlist should be main");
        assert!(titles[0].reason.contains("similar playlists"));
        for decoy in &titles[1..=5] {
            assert!(!decoy.main);
            assert_eq!(decoy.reason, "Possible decoy playlist");
        }
        assert_eq!(titles[6].reason, "Short extra");
    }

    #[test]
    fn rank_is_idempotent() {
        let mut titles = vec![
            mk_title(0, 42, 6, "10,11", "00010.mpls"),
            mk_title(1, 44, 6, "20,21", "00011.mpls"),
            mk_title(2, 43, 6, "30,31", "00012.mpls"),
        ];
        rank(&mut titles);
        let first = titles.clone();
        rank(&mut titles);
        assert_eq!(titles, first);
    }

    #[test]
    fn ranks_tv_disc_play_all_without_segments() {
        let mut titles = vec![
            mk_title(0, 88, 12, "", "VTS 01, PGC 1"),
            mk_title(1, 22, 3, "", "VTS 02, PGC 1"),
            mk_title(2, 22, 3, "", "VTS 03, PGC 1"),
            mk_title(3, 22, 3, "", "VTS 04, PGC 1"),
            mk_title(4, 22, 3, "", "VTS 05, PGC 1"),
        ];
        rank(&mut titles);
        assert!(!titles[0].main);
        assert!(titles[0].reason.contains("Play All"));
        assert!(titles[1..=4].iter().all(|t| t.main));
    }
}

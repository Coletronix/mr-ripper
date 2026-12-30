# Backend contracts

Each backend is a crate that depends on `mrr-core` and (except `engine`) on no sibling. Signatures here are fixed;
extra public items are welcome.

Common rules
- Rust 2024, stable, no C compilation and no `-sys` crates: the workspace must cross-check for
  `x86_64-pc-windows-gnu` and `aarch64-apple-darwin` from Linux. Third-party C libraries are only ever opened at run
  time with `libloading`, and their absence is a normal, explained state (`Error::MissingTool` / `Error::Protected`).
- No keys, key files, or key material of any kind in the source, tests or docs, and no code that derives, fetches or
  brute-forces keys. Decryption is only ever done by a library the user has installed.
- Never panic on disc content. Every parse is bounds-checked; malformed input gives `Error::Malformed`.
- Long loops honour `CancelToken`, and report `Event::Progress` about 5-10 times a second at most.
- `Title::regions` are half-open sector ranges: the first sector, and one past the last.
- Unit tests use synthetic bytes built in the test. No test needs a drive or the network.
- `cargo clippy -- -D warnings` clean. Plain, short comments that say why.

## mrr-discfs
    pub fn open(reader: Box<dyn SectorReader>) -> Result<ImageFs>;   // UDF first, then ISO 9660 (Joliet preferred)
    impl DiscFs for ImageFs                                           // list/size/open/extents/volume_label
    impl ImageFs { pub fn kind(&self) -> FsKind; pub fn reader(&self) -> Arc<Mutex<Box<dyn SectorReader>>>; }
UDF needs: anchor at 256, N-256 and N; main and reserve volume descriptor sequences; physical, sparable (as physical)
and metadata partitions (Blu-ray uses UDF 2.50 metadata partitions, with the mirror as fallback); short, long and
embedded allocation descriptors with continuation extents; File Entry and Extended File Entry; CS0 names.
`open` returns a reader that is `'static` (it shares the sector reader) and reads ahead in 64 KiB or larger pieces.

## mrr-device
    pub fn list_drives() -> Result<Vec<DriveInfo>>;     // path, vendor, model, firmware, reads_cd/dvd/bd, volume mount if any
    pub enum MediaState { Ready, NoDisc, TrayOpen, Loading }
    pub enum MediaProfile { None, CdRom, CdR, CdRw, Dvd(..), Bd(..), Other(u16) }  // from GET CONFIGURATION current profile
    pub struct Drive;  // an open drive
    impl Drive { open(path: &str) -> Result<Self>; info(&self) -> &DriveInfo; media_state(&mut self) -> Result<MediaState>;
                 profile(&mut self) -> Result<MediaProfile>; eject(&mut self) -> Result<()>; close_tray(&mut self) -> Result<()>;
                 lock_tray(&mut self, bool) -> Result<()>; set_speed_kbps(&mut self, Option<u32>) -> Result<()>;
                 blu_ray_has_aacs / dvd_has_css (&mut self) -> Result<Option<bool>>;  // from READ DISC STRUCTURE copyright info }
    impl SectorReader for Drive          // READ(10)/(12), split to the transport's limit, retry then Error::BadSector
    impl CdDrive for Drive               // READ CD with C2, TOC (all sessions), CD-Text, ISRC, MCN
Linux: SG_IO on /dev/srN, enumerate from /sys/class/block. Windows: IOCTL_SCSI_PASS_THROUGH_DIRECT on \\.\X:.
macOS: IOKit enumeration of IOBDMedia/IODVDMedia/IOCDMedia and drives; DKIOCCDREAD, DKIOCCDREADTOC, DKIOCCDREADISRC,
DKIOCCDREADMCN, DKIOCDVDREADSTRUCTURE, DKIOCBDREADSTRUCTURE ioctls, raw reads on /dev/rdiskN, `drutil`/DiskArbitration for eject.
Opening must work with O_NONBLOCK and an empty tray. SCSI encoding/decoding is separated from the transport and unit-tested.

## mrr-dvd
    pub fn scan(fs: &mut dyn DiscFs) -> Result<DvdScan>;
    pub struct DvdScan { pub titles: Vec<Title>, .. }      // core Titles; ids stable
    impl DvdScan { pub fn copy_title(&self, id: u32, source: &mut dyn SectorReader, out: &mut dyn Write,
                        subs: Option<&mut dyn SubtitleSink>, sink: &dyn EventSink, cancel: &CancelToken) -> Result<CopyStats>; }
    pub fn folder_reader(fs: Box<dyn DiscFs>, scan: &DvdScan) -> Result<Box<dyn SectorReader>>; // presents a VIDEO_TS folder in the LBAs the scan uses
    pub fn open_css(device_or_iso: &str) -> Result<CssReader>;   // libdvdcss via libloading; impl SectorReader
    pub fn css_available() -> bool;
`copy_title` writes one MPEG program stream with a continuous clock: cells are read in PGC order for the chosen angle, and
SCR/PTS/DTS are rewritten so every cell starts where the last one ended (use the NAV pack's VOBU start and end PTM). NAV packs
are dropped. A bad sector is retried, then replaced by a padding pack and reported through `Event::SectorIssue`.
A sector that is read but holds no MPEG pack (zeros) is left out and counted in `CopyStats::dropped_sectors`. Cells are left
out only when no player can reach them: not from the PGC's start, any chapter of any title, or a post-command, whatever the
conditions; the log names them.
`SubtitleSink` gets each subpicture stream so that the crate's `VobSubWriter` can write `.idx` + `.sub` (palette from the
PGC, size, language, and timestamps on the new clock).

## mrr-bluray
    pub fn scan(fs: &mut dyn DiscFs) -> Result<BdScan>;    // titles, uhd: bool, meta title from BDMV/META/DL/bdmt_*.xml
    impl BdScan { pub fn copy_title(&self, id: u32, clips: &mut dyn ClipSource, out: &mut dyn Write, sink: &dyn EventSink, cancel: &CancelToken) -> Result<CopyStats>; }
    pub trait ClipSource: Send { fn open_clip(&mut self, name: &str /* "00055" */) -> Result<Box<dyn Read + Send>>; }  // decrypted 192-byte packets
    pub struct PlainClips(Box<dyn DiscFs>);               // unencrypted discs and decrypted folders; encrypted units give Error::Protected
    pub fn open_libbluray(device_or_path: &str) -> Result<LibBlurayClips>;  // libbluray via libloading, bd_open + bd_open_file_dec
    pub fn libbluray_available() -> bool; pub fn is_encrypted(first_unit: &[u8]) -> bool;  // copy permission bits / sync byte check
`copy_title` writes a 188-byte-packet transport stream: plays items in playlist order, trims to in/out time, rewrites
PCR/PTS/DTS so the clock is continuous over clip joins, keeps continuity counters sane, writes one consistent PAT/PMT, and
drops packets of PIDs that are not in the playlist's stream table.

## mrr-cdda
    pub struct RipOptions { read_offset: i32, mode: Fast|Secure|Paranoid, max_rereads, use_c2, test_and_copy, overread, tracks: Vec<u8> }
    pub fn disc_tracks(toc: &Toc) -> Vec<AudioTrack>;
    pub fn rip(drive: &mut dyn CdDrive, toc: &Toc, options: &RipOptions, output: &mut dyn TrackOutput, sink, cancel) -> Result<RipReport>;
    pub trait TrackOutput { fn begin(&mut self, track: u8, samples: u64) -> Result<()>; fn write(&mut self, pcm: &[u8]) -> Result<()>; fn finish(&mut self, result: &TrackResult) -> Result<()>; }
    pub mod accuraterip (disc ids, URL, response parser, CRC v1 and v2, fetch, known drive offsets lookup by model, offset detection)
    pub mod musicbrainz (disc id: SHA-1 + the URL-safe base64 variant, lookup by disc id with TOC fallback, Cover Art Archive front cover)
    pub mod cdtext, pub mod cuesheet, pub mod log (human-readable log with a checksum), pub mod gaps (pregap detection from the TOC where possible)
Secure mode: read each block with C2; a clean block that agrees with its overlap is accepted, a suspect one is re-read (cache
defeated by an interleaved far read) until enough matching reads agree, per sector.

## mrr-engine modules (each independent of the job runner, which is written separately)
    pub mod tools:    pub struct Tools { ffmpeg, ffprobe, makemkvcon, mkvmerge, flac...: Option<Tool{path, version}>, libdvdcss, libbluray, libaacs: bool }
                      Tools::detect(overrides: &ToolPaths) -> Tools  // PATH, app dir, well-known install dirs per OS (Program Files, /Applications/MakeMKV.app, Homebrew)
    pub mod makemkv:  parse robot-mode lines (MSG, PRGV, PRGT, PRGC, DRV, TCOUT, CINFO, TINFO, SINFO; quoted CSV with escapes) into typed values;
                      pub fn scan(tool, source: &Source, min_length_secs, sink, cancel) -> Result<Disc>;
                      pub fn rip_title(tool, source, title_id, out_dir, sink, cancel) -> Result<PathBuf>;
                      pub fn backup(tool, source, out_dir, sink, cancel) -> Result<PathBuf>;
                      failure messages (expired evaluation/beta key, missing disc, unsupported drive for UHD) mapped to helpful Error::Protected/MissingTool text
    pub mod ffmpeg:   pub struct MuxJob { input, vobsubs, chapters, streams (with language/default/forced/title), output, title, tags };
                      pub fn remux(tool, &MuxJob, sink, cancel) -> Result<()>  // lossless MKV; LPCM from DVD/BD to pcm_s16le/s24le or FLAC
                      pub fn encode(tool, &MuxJob, &VideoPreset, sink, cancel) -> Result<()>  // H.264/HEVC/AV1 with software and hardware (nvenc, qsv, vaapi, amf, videotoolbox) encoders, probing which work
                      pub fn encode_audio(tool, input, &AudioFormat, tags, cover, output) -> Result<()>  // FLAC, ALAC, WAV, MP3, AAC, Opus
                      progress parsed from `-progress pipe:1`
    pub mod naming:   templates such as "{artist}/{album} ({year})/{track:02} - {title}" and "{name} ({year})/{name} - {title_no:02}";
                      sanitising for Windows, macOS and Linux (reserved names, trailing dots, length, no path escape from metadata values); never overwrite: " (2)"
    pub mod titles:   pub fn rank(titles: &mut [Title])  // main film vs episodes vs extras, duplicates, "Play All" titles, obfuscated playlists; fills main/reason/duplicate_of
                      pub fn clean_label(label: &str) -> String   // "AVATAR_AANG_THE_LAST_AIRBENDER" -> "Avatar Aang the Last Airbender", drops DISC_1/D1/16X9...

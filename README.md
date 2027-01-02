<img src="assets/icon.svg" width="64" height="64" alt="">

# Mr. Ripper

Turns CDs, DVDs, Blu-rays and 4K Ultra HD discs into files. Put a disc in, press **Rip**, and get an MKV of the film
or a tagged album. For Linux, Windows and macOS, written in Rust.

![A film disc being ripped](docs/images/film.png)

## What it does

- **Finds the film.** It reads the disc's playlists, picks the main film or the episodes, and leaves out repeats and
  menus. Everything else on the disc is one click away.
- **Keeps what is on the disc.** Lossless MKV copies video, audio and subtitles as they are, with chapters, languages
  and forced flags. Or it makes H.264, HEVC or AV1 files, on the graphics card when there is a fitting one.
- **Takes CDs seriously.** Doubtful sectors are read again, results are checked against AccurateRip, and names and
  covers come from CD-Text and MusicBrainz. FLAC, ALAC, WAV, MP3, AAC or Opus, with a cue sheet and a log.
- **Rips ROM game discs for Windows and Linux.** Detects PC (Windows/DOS) and console ROM discs, copies the full disc to
  ISO (with fsync durability and size verification), extracts disc files for mount-free Linux play, and generates
  portable `Play.bat` / `Play.ps1` (Windows) and `play.sh` / `.desktop` (Linux via Wine/DOSBox/emulators) launchers.
- **Backs up whole discs** to rip from later, without the disc. Backups stay listed, and folders of backups made with
  MakeMKV can be added to the list.
- **Names films for Jellyfin** if you want: `Film (2018)/Film (2018) - DVD.mkv`, extras in an `Extras` folder
  (Settings, File names). It looks up the film on [TMDB](https://www.themoviedb.org) automatically without an account
  (with [Wikidata](https://www.wikidata.org) as a fallback), and writes a full `movie.nfo` plus poster (`folder.jpg`),
  backdrop (`backdrop.jpg`, `landscape.jpg`) and clearlogo (`logo.png`) right beside the movie. You can still supply
  your own TMDB key in Settings if you prefer.
- **Tells you when it is done.** A message on your phone, a post on Discord or Slack, any webhook, or a script of yours,
  for whatever you pick: a finished queue, a failed rip, a disc that needs you. Set it up under **Plugins**; no code and no
  accounts of ours. [More kinds can be added](docs/plugins.md) with a small text file.
- **Works through a stack.** Several drives at once, a queue, and a mode that rips each disc as it goes in.
- **Custom themes.** Seven built-in themes (including a 1980s *Spaceballs* Mr. DVD CRT monitor theme built entirely
  with the theme system) plus full support for user-created `.json` / `.zip` themes with custom colours, shapes and
  artwork ([docs/themes.md](docs/themes.md)).

![An audio CD](docs/images/cd.png)

## What it needs

| Program | For | |
| --- | --- | --- |
| [FFmpeg](https://ffmpeg.org) | writing every file but WAV and ISO | needed |
| [libdvdcss](https://www.videolan.org/developers/libdvdcss.html) | copy-protected DVDs | either this or MakeMKV |
| [MakeMKV](https://www.makemkv.com) | copy-protected Blu-ray and 4K discs, DVDs too | free for DVDs; Blu-ray and 4K have a 30-day trial, then need a key |
| libbluray | reading Blu-rays without a detour | unlocks discs through MakeMKV's library, or libaacs with your own key file |

Nothing has to be prepared. When a disc needs one of these, its page says so and offers to get it from the official
place for your system, shows the commands first if you want to see them, and reads the disc again when it is done:

| | FFmpeg | Protected DVDs | MakeMKV |
| --- | --- | --- | --- |
| Debian, Ubuntu | apt | apt (`libdvd-pkg`) | Flathub |
| Arch | pacman | pacman | Flathub |
| Fedora, openSUSE | dnf, zypper | MakeMKV | Flathub |
| Windows | winget | MakeMKV | winget |
| macOS | Homebrew | Homebrew | its download page, by hand |

![A protected disc that needs MakeMKV](docs/images/setup.png)

**Settings → Tools** shows what is installed, where MakeMKV's licence stands, and whether your drive hands out the data
of 4K discs. A MakeMKV key is entered there or on the disc's page. MakeMKV checks and keeps it; Mr. Ripper does not.

Mr. Ripper contains no keys and does not break copy protection itself; it uses these programs when you have installed
them. Copying protected discs is not legal everywhere, even discs you own: check the law where you live.

## Command line

```
mrrip drives                     list the drives
mrrip scan                       show what is on the disc
mrrip rip -o ~/Films -f hevc     rip the film as HEVC
mrrip rip film.iso --title 1,3   rip two titles of an image
mrrip rip -o ~/Games -f bundle   rip a ROM game disc for Windows & Linux
mrrip backup                     back up the whole disc, to rip from later
mrrip backups                    list the backups
mrrip rip --jellyfin --year 2018 name the film the way Jellyfin likes
mrrip setup makemkv              install something that is missing
mrrip plugins                    list the plugins; try one with: plugins test phone
mrrip check-4k                   see whether the drives read 4K discs
```

`mrrip --help` lists the rest.

## Building

Install [Rust](https://rustup.rs) and a C compiler, then:

```
cargo run --release -p mr-ripper            # the window; add -- --demo to try it without a disc
cargo run --release -p mrr-cli -- scan      # the command line
cargo test --workspace
```

`packaging/` has the scripts for the `.deb`, the Windows installer and the macOS app. On Linux your user must be able to
open the drive, which usually means being in the `cdrom` group.

| Crate | Job |
| --- | --- |
| `core` | the types everything shares |
| `device` | drives, over SCSI commands, on each system |
| `discfs` | UDF and ISO 9660 |
| `dvd`, `bluray`, `cdda` | what each kind of disc holds and how to read it |
| `engine` | scanning, the queue, FFmpeg and MakeMKV, installing them, settings |
| `app`, `cli` | the window and the command line |

## Licence

MIT or Apache 2.0, as you like. [NOTICE.md](NOTICE.md) lists the fonts and icons by others.

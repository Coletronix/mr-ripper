# Plugins

A plugin says what is done when something happens: a rip is finished, a disc cannot be read. It is a folder with a text
file in it, `plugin.toml`, and no code. The ones that come with Mr. Ripper are
[made the same way](../crates/engine/plugins).

To add one, press **Plugins → Open the plugins folder**, put its folder there and press the button to look again. It
stays off until you have seen where it sends to or what it runs, and allowed that. If any file in its folder changes
later, it asks again; so a script that comes with a plugin should keep what it writes somewhere else. The folder may have
up to 1000 files and 32 MB.

## An example

```toml
name = "Gotify"
about = "Messages through your own Gotify server."
icon = "bell"
needs = "0.1.0"                # the oldest Mr. Ripper it works with
help = "In Gotify, make an application and copy its token."

[[ask]]
id = "server"
label = "Server"
hint = "https://gotify.example.org"

[[ask]]
id = "token"
label = "Token"
kind = "secret"

[send]
url = "{server}/message"
headers = { X-Gotify-Key = "{token}" }
json = { title = "{title}", message = "{message}", priority = "{priority}" }
```

## A script of yours

This needs no new plugin: choose the script under **Plugins → Run a script**. It is started for every event, or for those
you pick, with the event's name and the [details](#details) as JSON:

```sh
#!/bin/sh
case "$1" in
  rip.finished) echo "$MRR_TITLE" >> ~/rips.txt ;;
  rip.failed)   echo "$2" | jq -r .error >> ~/failed.txt ;;
esac
```

Events wait for each other, so a slow script never runs twice at once. If the list of files is very long, it is left out
of the argument; standard input always has everything.

If Mr. Ripper is closed, a script that is running goes on, but events that were waiting for it are not passed on.

On Windows, choose a `.ps1`, `.exe`, `.bat` or `.cmd` file. Batch files (`.bat`, `.cmd`) take some characters in a disc's
name for commands. In their `MRR_*` variables `& | < > ^ % "` are therefore `_`, and lists have `;` between their entries.
A folder or file with such a character in its name has its real name only in the JSON, so a `.ps1` script is the better
choice.

## The file

| Key | |
| --- | --- |
| `name` | needed |
| `about` | one line for the list |
| `icon` | `device-mobile` `discord-logo` `slack-logo` `telegram-logo` `globe-simple` `terminal-window` `envelope` `bell` `chat-circle` `megaphone` `house` `folder` `lightning` |
| `help`, `website` | shown at the top of its page |
| `needs` | a version; an older Mr. Ripper says so instead of guessing |
| `every_event` | `true` to start out with every event instead of the most important ones |
| `matches` | beginnings of links that belong to it: such a link pasted on the Plugins page goes into its first field |

**`[[ask]]`** is a field on the plugin's page, in this order.

| Key | |
| --- | --- |
| `id` | small letters, digits and `_`; used as `{id}` |
| `label`, `hint`, `note` | its name, the text in the empty field, the text under it |
| `kind` | `text`, `secret` (hidden), `file`, `switch` (`true` or `false`), `choice`, `channel` (a made-up name nobody guesses) |
| `value` | what it is at first |
| `options` | for a choice: `[{ value = "a", label = "First" }]` |
| `optional` | may stay empty |
| `more` | goes under "More settings" |
| `qr` | a text that is shown as a code to scan |

Then one of the two things a plugin can do:

- **`[send]`** a web request: `url`, `method` (POST if not given), `headers`, and `json` or `text`.
- **`[run]`** a program: `program` and `args`. No shell is involved, and what
  batch files would take for commands is replaced (see above). `{plugin}` is the
  plugin's own folder, for a script that comes with it: `program = "{plugin}/tell.sh"`. The program gets every detail as an
  environment variable (`MRR_TITLE`, `MRR_FOLDER`; lists have one entry a line) and all of them as JSON on its standard
  input. An exit code other than 0 counts as a failure, and the last line of its error output is shown. After 12 hours it is
  stopped.

`{name}` stands for a field or a detail. A JSON value that is nothing but one name keeps its type, so `"{files}"` becomes a
list, and `"{details}"` an object with everything. A header or JSON entry is left out when all names in it are empty.
In an address, what is filled in after the beginning is escaped. `{server:host}` is an address without `https://`, and
`{server:secure}` tells whether it is `https`. `{title:slack}` is a text in which Slack finds no mentions or links.

Names come from discs and from the internet. In `[run]`, one that is an argument by itself can begin with `-` and be taken
for an option; `["--", "{disc}"]` or the environment variables are safer.

There are no conditions, loops or answers to read. What needs those is a job for `[run]`.

## Events

| Event | When | On at first |
| --- | --- | --- |
| `queue.finished` | All rips are finished. The last one in the queue ended | yes |
| `rip.finished_with_problems` | A rip has problems. Files were made, but something is missing or damaged | yes |
| `rip.failed` | A rip failed | yes |
| `rip.finished` | A rip is finished. Every time, without problems |  |
| `rip.queued` | A rip was added to the queue |  |
| `rip.started` | A rip started |  |
| `rip.progress` | A rip is 25, 50 or 75% done |  |
| `rip.disc_free` | The disc can come out. Reading is over; writing the files may go on |  |
| `rip.file_written` | A file was written. Once for each file. Mostly for scripts |  |
| `rip.cancelled` | A rip was stopped by hand |  |
| `disc.unreadable` | A disc could not be read | yes |
| `disc.inserted` | A disc went in |  |
| `disc.ready` | A disc was read. What is on it is known and it can be ripped |  |
| `disc.film_identified` | A film was recognised |  |
| `disc.removed` | A disc came out |  |
| `drive.connected` | A drive was connected |  |
| `drive.disconnected` | A drive was disconnected |  |
| `attention.setup_needed` | Something has to be installed or set up. For the disc in the drive | yes |
| `attention.film_unknown` | A film was not recognised. While ripping automatically, so its name may be wrong | yes |
| `attention.licence` | MakeMKV's licence needs a look. It ends within a week, has ended, or MakeMKV is too old | yes |
| `attention.low_space` | There is not enough space for a rip | yes |

A test is called `test`. Someone who gets messages hears of one thing once: `rip.failed` is left out for those who also
listen to `attention.low_space`, and `queue.finished` after a single rip for those who heard how that ended. Programs
get every event they listen to.

A web request that fails because the service is away or busy is tried twice more, after 5 and 40 seconds.

## Details

Those that do not fit an event are left out.

| Detail | |
| --- | --- |
| `event` | the event's name, such as rip.finished |
| `title` | one line that says what happened |
| `message` | a sentence more about it; can be empty |
| `time` | when, in UTC: 2026-12-30T18:04:05Z |
| `computer` | this computer's name |
| `level` | info, warning or error |
| `priority` | 3, or 4 when something is wrong |
| `color` | a colour for the level, as a number |
| `drive` | the drive, or the image or folder ripped from |
| `disc` | the disc's name |
| `disc_type` | DVD, Blu-ray, 4K Ultra HD, Audio CD, Game disc |
| `film` | the film's title, when it was recognised |
| `year` | the film's or album's year |
| `album` | the album's title |
| `artist` | the album's artist |
| `rip` | the rip's number |
| `kind` | rip, or backup for a copy of the whole disc, also as an ISO image; left out when a queue had both |
| `format` | what is made: Lossless MKV, FLAC |
| `folder` | the folder the files go to |
| `files` | the files made so far, with their paths |
| `file` | the file that was just written |
| `bytes` | the size of the files, or of the one file |
| `size` | the same in words: 42.1 GB |
| `seconds` | how long the rip took so far |
| `duration` | the same in words: 1 h 02 min |
| `percent` | 25, 50 or 75 |
| `problems` | what is wrong with a finished rip |
| `error` | why it failed |
| `finished` | how many rips of the queue went well |
| `with_problems` | how many finished with problems |
| `failed` | how many failed |
| `cancelled` | how many were stopped |

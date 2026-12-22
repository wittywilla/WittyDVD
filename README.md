# WittyDVD

Plays DVD images and `VIDEO_TS` folders in WittyMediaServer the way a DVD player does, with their real menus. You need it if your disc libraries hold DVDs.

It's a module of [WittyMediaServer](https://github.com/wittywilla/WittyMediaServer) ([wittymediaserver.com](https://wittymediaserver.com)), on module API 7: the server starts it when a DVD is wanted and stops it when it is idle. This version is for WittyMediaServer 0.10.0-alpha and later, as its `witty.json` says.

<!-- pictures -->

![A DVD's own animated menu in a browser](docs/images/dvd-menu.webp)

<sub>The disc's own menu, in a browser. [Sintel](https://durian.blender.org/), Blender Foundation, [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/), from its original DVD.</sub>

![A disc's page](docs/images/dvd-item.webp)

<sub>A disc's page in WittyMediaServer. [Sintel](https://durian.blender.org/), Blender Foundation, [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/).</sub>

![A disc in the tray](docs/images/dvd-tray.webp)

<sub>A disc going in. [Sintel](https://durian.blender.org/), Blender Foundation, [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/).</sub>

![The Playback and discs page in Settings](docs/images/settings-playback.webp)

<sub>Settings, Playback & discs, in WittyMediaServer.</sub>

<!-- /pictures -->

## What it does

- **Plays the disc's own program:** first play, menus with highlighted buttons, titles, chapters, angles, audio and subtitle choices, stills, resume points and parental blocks. It runs the disc's commands in a small virtual machine.
- **Reads without mounting:** `.iso` and `.img` images and `VIDEO_TS` folders, through WittyDisc.
- **Draws subtitles and button highlights** from the disc's own sub-pictures and palette.
- **Copes with damage:** each table of an index file is read from whichever copy (IFO or `.BUP`) has it whole, tables that disagree are mended from the ones that agree, and unreadable sectors are passed over. Malformed tables, commands and sub-pictures are refused rather than trusted. See [docs/QUIRKS.md](docs/QUIRKS.md).
- **Diagnoses a folder or an image.** An administrator picks one, in a library or not, and learns what is on it, what is damaged and whether it is copy-protected.
- **Refuses scrambled discs.** CSS-protected images are detected and refused with a clear message. Nothing is ever decrypted. The server makes its own check as well, whatever a module says.
- **Tells you what's on a disc.** The `wittydvd` command-line tool lists titles and menus, simulates a run through the menus, and reports dead ends.
- **Finds the film among decoys.** A scoring engine ranks every title from the unencrypted index and the disc's own commands, and says how sure it is and why. It looks at distinct video, cells replayed, shuffled, hollow, overlapping or missing from the disc's own address tables, title sets with no video, looping chains, where first play and the menu's Play button go, and which titles nothing leads to. It finds a film that only the disc's commands put together, a film cut into several titles, a TV disc's episodes and its play-all title, and the angles and cuts of a film. It doesn't bypass CSS. See [docs/TITLE-HEURISTICS.md](docs/TITLE-HEURISTICS.md).

Decoding the video and audio is left to the player: WittyDVD says which bytes to play, when, and what to draw over them. Turning those steps into streams stays with the server.

How to use it is in **Help** inside WittyMediaServer: see DVDs. How titles are ranked is in [docs/TITLE-HEURISTICS.md](docs/TITLE-HEURISTICS.md), and what odd discs do and how each case is handled in [docs/QUIRKS.md](docs/QUIRKS.md). None of the title mapping has been run against a physical disc yet: it is tested on synthetic discs that the test code writes.

## How to get it

An admin adds it from the module store inside WittyMediaServer: **Settings → Module store**, then **Browse**, then
**Install** on WittyDVD. This version is built for module API 7 and fits WittyMediaServer 0.10.0-alpha and later.
Servers 0.9.x keep the 0.6.x line.

## What it needs

- The server's `transcode`, which turns a title's bytes into a stream. The server checks every pack it reads, and
  stops at the first scrambled one.
- [WittyDisc](https://github.com/wittywilla/WittyDisc)'s crates, which read the images (`witty-isofs`, `witty-disc-fs`)
  and serve the disc session's routes (`witty-disc-session`, `witty-disc-routes`). They are built in.
- No media comes with it.

It's written in Rust, with no `unsafe` code and no network code in the engine, from the published disc structure.
Idle, the module uses about 2 MB and no CPU; the server stops it when nobody needs it.

## The parts

| Crate | What it is |
|---|---|
| `crates/witty-dvd` | The engine: index files with their backups, the navigation virtual machine, menus and buttons, sub-pictures, which title is the film, episodes and versions, the disc check, and the player session (`witty_dvd::player`), which WittyMediaPlayer links too |
| `crates/wittydvd` | The module: its routes, a DVD's page, an administrator's names and choice of film, its settings, the disc session's routes (mounted from `witty-disc-routes`), and the command-line tool |

## Its part of every app

A DVD's page in every WittyMediaServer app has these sections between the title's header and its cast, in this
order, each left out when it has nothing to show. They are drawn by every app from the module's `screens.json` and
its `GET /discs/{id}` answer:

| Section | What it shows |
|---|---|
| This disc can't be played | A scrambled disc: what happened, that nothing was decrypted or copied, and what the disc's index still says |
| Feature Presentation | Play the film (the whole of it, however the disc cuts it up) and how many scenes it has |
| Scenes | The film's chapters as pictures, each playing from its start |
| Episodes | A TV disc's episodes in viewing order |
| Other versions | Other cuts, camera angles and parental versions than the one Play plays |
| Bonus material | The disc's other titles worth watching, without its decoys |
| Disc menus | Shortcuts straight into the disc's own menus |
| Why this title | Which title is the film, why, how sure the engine is, and the other candidates |
| Diagnosis | What was wrong with this copy and what was mended, and for an administrator **Check this disc** |

**The player is each app's own:** playing the disc, its menus and buttons, and the remote are the app's native player
screen, from the disc session's routes. The module's settings (region, parental level and country, the languages a
disc starts in, low power) are drawn by the host from `settings.json`.

## Building and testing

You need Rust 1.96 and the `witty` tool (`cargo install --locked --git https://github.com/wittywilla/WittyModule --branch sdk/witty-0.10 witty-cli`).
Tests that write synthetic discs use sparse files: on a disk without them, point `TMPDIR` at one that has them.

```bash
cargo fmt --check
```

```bash
cargo clippy --all-targets --all-features -- -D warnings
```

```bash
cargo test --all-features
```

```bash
witty check --strict
```

```bash
witty test
```

The parsers' fuzz seeds, the stress disc's memory budget (`crates/witty-dvd/tests/memory_budget.rs`) and the
ranking scenarios run with every test. The disc used in `real_disc` and `real_disc_subtitles` is the tester's own
(`WMS_TEST_ISO`); without one they skip.

To look at a disc by hand:

```bash
cargo run -p wittydvd -- info MY_DISC.ISO
```

| Command | What it shows |
|---|---|
| `wittydvd info <disc>` | Titles, menus, languages and the first-play program |
| `wittydvd rank <disc> [json]` | Which title is the film, the episodes and decoys, how sure it is and why |
| `wittydvd walk <disc> [button...]` | Simulates inserting the disc, then pressing menu buttons by number |
| `wittydvd crawl <disc>` | Presses every button of every menu and reports dead ends |
| `wittydvd pgc <disc> <fp, vmgm, vtsm or vts> <vts> <pgcn>` | The commands of one program chain |
| `wittydvd dump <disc> <fp, vmgm, vtsm or vts> <vts> <pgcn>` | The same chain with its cells |
| `wittydvd render <disc> <dir>` | The menus as PNG pictures |
| `wittydvd play <disc> [MiB]` | Plays the film as the player does and reads its stream (64 MiB at most) |
| `wittydvd disc cat\|ls <disc> [file]` | A file inside the image, or the list of them |
| `wittydvd version` | The version (also `--version`, `-v`) |

To use it as a library, `witty_dvd::Opened::open` opens an image or folder (or `Opened::from_fs` any
`witty_disc_fs::DiscFs`), and `witty_dvd::Nav` is the navigator. `Opened::analyze` gives the whole answer: the pick
with its confidence and evidence, what to play for it, its versions and the episodes. `witty_dvd::player::open` gives
a disc session on WittyDisc's contract, and `witty_dvd::player::guide` the guide a player shows.

How the Go became Rust, part by part and test by test, is in [docs/RUST-PORT.md](docs/RUST-PORT.md).

## Licence

GNU Affero General Public License v3.0 (or later): see [LICENSE](LICENSE) and [NOTICE](NOTICE). If you redistribute it or build on it, please keep the NOTICE attribution. It's an original implementation and contains no code from other disc libraries.

## Releasing

`witty bump` raises the version everywhere it is written; `witty needs-bump` fails when code changed since the last
tag and the version didn't. A tag `v<version>` builds, signs and publishes the packages (`witty pack`, with the
`WITTY_KEY` secret of the `release` environment). How releases and withdrawals work is in the SDK's
[RELEASING.md](https://github.com/wittywilla/WittyModule/blob/sdk/witty-0.10/docs/RELEASING.md).

<!-- witty -->
## Releases

A `v<version>` tag that matches `witty.json` builds the packages, signs them and publishes a release
(`.github/workflows/release.yml`). The *withdraw* workflow on the *Actions* tab takes a version back.
<!-- /witty -->

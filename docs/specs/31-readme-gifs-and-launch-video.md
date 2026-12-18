# 31 · README screen-to-screen GIFs & 40-second Apple-vibe launch video

Status — In progress

Both README walkthroughs shipped under ADR-0032. The external video
and contact sheet still need verification outside this repository.

## Problem

`keel/README.md` currently holds static PNG screenshots inside Wave 2 animated media slots, and launching Keel publicly requires both compact screen-to-screen GIFs inside `keel/docs/assets/` and a tight 40-second `1920x1080` product video rendered externally without polluting the Rust repository.

## Requirements

### 1. Public-Safe Screen-to-Screen README GIFs (`keel/docs/assets/`, `keel/README.md`)

- Produce two palette-optimized screen-to-screen GIF walkthroughs (`<= 2.5 MiB` each) built from Wave 1 Quiet Craft Studio using synthetic public-safe API fixtures (`macbook-pro`, `mac-mini`, `linux-box`, zero personal usernames/paths/hostnames):
  - `keel/docs/assets/overview-tour.gif`: Studio Overview flow (host health, Light/Dark polish, InfoTip hover / Recover drawer preview, quota strip).
  - `keel/docs/assets/workers-takeover.gif`: Workers live view -> filter / host toggle -> Watch Dock expand + terminal preview flow.
- Wire both GIFs into the existing Wave 2 media slots in `keel/README.md` while keeping relative links valid under `test_standalone_links.py` and `public_tree`.

### 2. 40-Second Apple-Vibe Product Launch Video (External Scratch Workspace)

- Build a deterministic `1920x1080` @ 30fps, 40-second (1200 frames) Remotion launch video in an isolated workspace outside `keel/`:
  - Multi-beat pacing following virtual-lens cinematography (tight Studio macro opening -> full multi-box Quiet Craft overview -> live worker Watch/Takeover beat -> quota + anonymized `keel report --share` beat -> 3-way install & product page closer).
  - Unbranded clean device/window geometry, crisp typography, smooth transitions, zero synthetic personal data.
- Render final H.264 MP4 + a `4x3` visual contact sheet outside `keel/` for human inspection.

## Verification

- `overview-tour.gif` and `workers-takeover.gif` exist, are `<= 2621440` bytes each, decode cleanly via `ffprobe`, and contain zero personal identifiers.
- `python3 -B keel/tests/test_standalone_links.py` and `cargo test --locked public_tree` pass.
- Visual contact sheet (`4x3`) confirms legible framing, palette consistency, and zero cut-off text in the 40s `.mp4`.

# 29 · Lightweight macOS menu-bar companion

Status — Implemented

Decision record — ADR-0030

## Problem

macOS users supervising Claude Code, Codex, Antigravity, Cursor, and Kiro want at-a-glance quota, governor status, and active worker visibility directly in their menu bar—with one-click Start/Stop Studio and browser handoff—without installing Electron or Node dependencies.

## Requirements

### 1. Native Swift 6 AppKit Companion (`keel/macos-tray/`)

- Implement `keel/macos-tray/Sources/KeelMenuBar.swift` using AppKit (`NSApplication`, `NSStatusBar`, `NSMenu`, bounded `URLSession` timeouts) with zero external CocoaPods/SPM dependencies.
- Poll loopback Studio endpoints (`http://127.0.0.1:7420/api/status`, `/api/workers`, `/api/quota`) cleanly on a bounded timer, degrading gracefully when Studio is offline.
- Display concise status bar title/icon badge plus dropdown menu sections:
  - Governor state & online host summary
  - Provider quota remaining lines
  - Active workers count and top busy workers (public-safe display)
  - Actions: **Open Studio** (`http://127.0.0.1:7420`), **Start Studio** / **Stop Studio** (spawning or cleanly terminating managed local `keel ui`), **Refresh Now**, and **Quit**.
- Provide `keel/macos-tray/Info.plist` (`LSUIElement = true`, valid bundle identifier) and `keel/macos-tray/README.md`.

### 2. Packaging & Verification Script (`keel/macos-tray/build-dmg.sh`)

- Add `keel/macos-tray/build-dmg.sh` supporting `--dry-run`, `--app-only`, and standard `.dmg` creation via `swiftc` and `hdiutil`.
- Ensure build artifacts go to gitignored / scratch build output locations so `git status` stays clean after verification, and pass `public_tree` checks (no personal identifiers).

## Verification

- `bash -n keel/macos-tray/build-dmg.sh` and `keel/macos-tray/build-dmg.sh --dry-run` pass.
- `keel/macos-tray/build-dmg.sh --app-only` compiles `KeelMenuBar.swift` cleanly with `/usr/bin/swiftc` on macOS Apple Silicon / Intel without warnings or errors.
- `cargo test --locked public_tree` passes cleanly.

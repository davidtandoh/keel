# Keel Menu Bar

See the governor, active worker count, and lowest current quota without opening
Studio. Open the menu for host memory, swap use, and provider details. Select
**Active Workers** or a worker to open Studio’s Workers view.

## Build and install

Use macOS 13 or later with Xcode Command Line Tools that provide Swift 6 at
`/usr/bin/swiftc`. Install the [Keel CLI](../README.md) to start Studio from
the menu. The app uses AppKit and Foundation with no package dependencies.

From this directory, choose a command.

| Command | Result |
| --- | --- |
| `./build-dmg.sh --dry-run` | Print the steps without writing files. |
| `./build-dmg.sh --app-only` | Build `build/KeelMenuBar.app` for this Mac. |
| `./build-dmg.sh` | Build the app and `build/KeelMenuBar.dmg`. |

Open the disk image, drag **KeelMenuBar** to **Applications**, then open the
app. It appears in the menu bar. The local build uses an ad hoc signature
and has no notarization. Use `--out-dir DIRECTORY` to put all build products
elsewhere. Before running the public-tree check, move the build directory
outside the source tree. The compiler cache can contain local paths.

## Connect to Studio

The app checks `http://127.0.0.1:7420` every 10 seconds. **Refresh Now** polls
immediately. Cached quota readings stay out of the menu bar percentage.

- **Start Studio** runs `keel ui --bind 127.0.0.1:7420` by default. The app
  checks `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, then `PATH`.
- **Stop Studio** stops the process this app launched. For an existing Studio,
  the menu explains where to stop it. **Quit** leaves Studio running.
- **Open REx** is available for a loopback `rex_url` reported by Studio or
  an explicit `KEEL_REX_URL`. Only the explicit setting accepts a tailnet
  address under `.ts.net` or in `100.64.0.0/10`.

To set a different port, launch the executable from a terminal.

```sh
KEEL_STUDIO_URL=http://127.0.0.1:8420 \
  build/KeelMenuBar.app/Contents/MacOS/KeelMenuBar
```

Both settings accept HTTP or HTTPS origins without credentials, paths, queries
or fragments. Studio accepts `127.0.0.1`, `localhost` (mapped to `127.0.0.1`)
and `[::1]`. An invalid Studio address falls back to the default. **Start
Studio** uses the configured HTTP address. HTTPS requires an existing server.

## Check the data and URL handling

```sh
mkdir -p build
/usr/bin/swiftc -swift-version 6 -warnings-as-errors -parse-as-library -D TESTING \
  -framework AppKit -module-cache-path build/modules \
  Sources/KeelMenuBar.swift Tests/TrayTests.swift -o build/TrayTests
build/TrayTests
```

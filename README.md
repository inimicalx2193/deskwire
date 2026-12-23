# Deskwire

Use a Windows computer from your Mac, over your own network. Works with Windows Home.

- Quick enough for everyday work: text stays pixel-exact, and video is used only where the screen changes a lot.
- Copy text and files on one computer and paste them on the other.
- Private: a one-time code pairs the two computers, everything between them is encrypted, and there is no
  account or outside server.

Deskwire is new, and nobody outside the project has reviewed its security. Use it on networks you trust, and
do not open its port to the internet.

## Install

Get both files from the Releases page.

**On Windows** (10 or 11, 64-bit), run `Deskwire-Setup.exe`. It is not signed with a paid certificate, so
Windows may say it "protected your PC": choose **More info**, then **Run anyway**. When Windows asks about
network access, allow it for the kind of network you use, private or public.

**On the Mac** (Apple silicon or Intel, macOS 11 or later), open `Deskwire.dmg` and drag Deskwire to
Applications. macOS blocks it the first time: open it once, then go to **System Settings > Privacy &
Security** and choose **Open Anyway**. Allow local network access when it asks.

**To connect them**, click **Pair a device** in Deskwire on Windows. On the Mac, enter the address and code it
shows. You only need to do this once. To pair with another computer, choose **Forget This Computer and Quit**
in the Mac's Deskwire menu.

## Use

On the Mac, closing the window disconnects and leaves Deskwire in the menu bar. Its menu shows the status and
has Open, Disconnect and Quit.

| On the Mac | On Windows |
|---|---|
| Left Command or Control | Ctrl, so Cmd+C and Cmd+V work as usual |
| Right Command | Windows key |
| Option | Alt |
| Cmd+Q | Quits Deskwire; not sent |
| Ctrl+Cmd+F | Toggles full screen; not sent |

On Windows, closing the window keeps Deskwire running, with an icon near the clock. **Quit** stops it. One Mac
can be connected at a time; a new one replaces it. **Show log** shows recent events, which are also saved to
`%USERPROFILE%\.deskwire\log.txt`.

### Copying text and files

Copy on either computer and paste on the other. Files are sent as soon as they are copied. A pop-up on the Mac
shows the progress and says when they can be pasted. Copying something else stops a transfer.

- What you copy on the Mac is shared only while the Deskwire window is in use.
- What you copy on Windows is shared the whole time the Mac is connected.
- Text that a password manager marks as private is not sent.
- One copy can hold up to 1 GB and 10,000 items. Links inside folders are left out.
- Received files are kept in the `received` folder in `.deskwire`, for the last two copies at most. They are
  deleted when Deskwire starts, so paste them somewhere to keep them.

### Known limits

- Admin prompts and the lock screen cannot be seen or controlled. While a window that runs as administrator is in
  front, Windows ignores the Mac's mouse and keyboard. The Mac shows a message in both cases.
- Only the first display is shared. No sound. The clipboard carries plain text and files, not pictures.
- Windows "N" editions need Microsoft's Media Feature Pack.
- Pointers that invert the colours beneath them are drawn in black.

### Remove it

On Windows, uninstall Deskwire in Settings. On the Mac, quit it and move it to the Trash. Both keep their keys
in a `.deskwire` folder in your home folder; delete that too to forget all pairings.

## How it works

1. The screen is compared with what the Mac already shows, in strips 64 pixels wide and one row high.
2. Strips that only moved (scrolling) are sent as a move.
3. The rest is sent as exact pixels if that fits the link's current speed.
4. Otherwise the costliest areas go as H.264, and are replaced with exact pixels once they settle.

At most two frames are on the way at once. On a slow link, frames are skipped rather than queued.

Everything goes over one TCP connection to port 47800, encrypted with the Noise protocol. Windows ignores
addresses outside the local network.

## Build

- `core`: protocol, encryption, file copies and change planning, shared by both sides.
- `host`: the Windows side. Capture, H.264, input and clipboard.
- `mac`: the Mac app.
- `testclient`: headless client that measures the host and checks its picture.
- `icon`: the app icon. `make-icon.ps1` draws it again after a change.
- `installer`: the Windows installer, and a script that collects the licences of the libraries used.

**Windows** needs Rust (`x86_64-pc-windows-gnu`). Set a short output folder first, because long paths break
the build:

    $env:CARGO_TARGET_DIR = "$env:USERPROFILE\dw-target"
    cargo test
    cargo build --release

This makes `deskwire-app.exe`, and `deskwire-host.exe` for use in a terminal:
`deskwire-host [--bind ADDR:PORT] [--fps N] [--pair]`.

**The Mac app** needs a Mac with Apple's command line tools (`xcode-select --install`) and Rust
(https://rustup.rs). This makes `dist/Deskwire.dmg`:

    bash mac/build.sh

To check the Mac code for errors on Windows, without linking it:

    rustup target add aarch64-apple-darwin
    cargo check -p deskwire-mac --target aarch64-apple-darwin

**Tests** on Windows. The scripts move the pointer and use the clipboard for a few seconds:

    bench\run.ps1 -Bin <folder with the built programs> -Work <temporary folder>
    bench\test-app.ps1 -Bin <the same> -Work <the same>    # clicks through the app window
    bench\test-files.ps1 -Bin <the same> -Work <the same>    # copies files both ways
    bench\test-stuck-keys.ps1 -Bin <the same> -Work <the same>    # after run.ps1, which makes its keys
    cargo test -- --ignored    # also tests the video encoder

**To release**, set the version in `host/Cargo.toml` and `mac/Cargo.toml`, run `cargo check` to update
`Cargo.lock`, and push a tag such as `v0.1.0`. GitHub builds both downloads and makes a draft release to check
and publish.

## Licence

[MIT](LICENSE). The libraries it uses are listed in [THIRD-PARTY.txt](THIRD-PARTY.txt).

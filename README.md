# Deskwire

**A remote desktop made for working with AI agents.** Run your agents on a Windows computer, in WSL, a terminal
or an editor, and work with them from your Mac as if you were sitting there.

Working with agents is mostly typing prompts, watching output scroll past, reading diffs and checking the result in
a browser. Deskwire is built around exactly that:

- **Prompts:** what you type goes out as small, exact changes, so it shows up quickly.
- **Terminal output:** scrolling is sent as "move this area", so long output stays smooth and readable.
- **Code and diffs:** text ends up pixel-exact, not blurred by video compression.
- **Checking results:** it shows the whole desktop, so browsers and other apps work too, not only the terminal.
- **Passing things along:** copy text and files, such as logs or screenshots saved as files, on one computer and
  paste them on the other.

It works with any agent, because it shares the screen and needs nothing from the agent itself. It runs on Windows
Home, over your own network. A one-time code pairs the two computers, everything between them is encrypted, and
there is no account or outside server.

Deskwire is new, and nobody outside the project has reviewed its security. Use it on networks you trust, and
do not open its port to the internet.

## Why it feels quick

Most remote desktop apps either send the whole screen as video or were designed for many jobs at once. Deskwire
has its own protocol for one job: working with agents, terminals, editors and browsers on a computer in the same
network. It looks at what changed and sends each part the cheapest way:

| What changed | What is sent |
|---|---|
| Typing, menus, small changes | Only the changed pixels, exactly. No video encoder adds delay or blur. |
| Scrolling | "Move this area up", plus the new rows |
| Video, or a whole new page | H.264 from the graphics card, then exact pixels as soon as it settles |
| The mouse pointer | Nothing for each move. The Mac draws the pointer itself, so it never lags behind your hand. |

It also avoids building up delay:

- **Old frames are skipped, not queued.** At most two frames are on the way at once. When the network slows
  down, you get fewer frames, but the newest ones.
- **It adapts with every frame.** Each confirmation from the Mac updates the speed estimate, which decides how
  much goes as exact pixels and how much as video.
- **Lost packets are noticed sooner.** If a frame is not confirmed within 30 ms, tiny messages follow it, so the
  network reports the loss instead of waiting for a timeout of 300 ms or more.
- **Copies wait their turn.** The screen always goes before copied text and files.

### Compared with others

| | How the screen is sent | Text | Windows Home |
|---|---|---|---|
| **Deskwire** | Exact pixels, moves and video, chosen for each area | Exact, or sharpened moments after a big change | Yes |
| **RustDesk** | Always video | Slightly lossy | Yes |
| **Sunshine and Moonlight** | Always video, made for games | Slightly lossy; depends on the bitrate | Yes |
| **VNC** | Changed areas as pictures; varies by app | Exact or lossy, depending on settings | Yes |
| **Microsoft RDP** | A mix of methods, built into Windows | Sharp | Cannot be connected to |

Others are the better choice for some things. RustDesk works over the internet, and has sound and support for
several screens. Sunshine is better for games and video. RDP is far more mature. The RustDesk row comes from
reading the source of version 1.5.5; the others describe how those tools generally work.

### Measurements

On a laptop with a GeForce GTX 1650 Ti, at 1920 x 1080:

| | |
|---|---|
| From capturing a change to having the picture ready, in ordinary use | 1.7 ms typical, 5.4 ms for the slowest 5% |
| Switching browser tabs, until the new page starts to appear | about 100 ms; about 180 ms on a simulated 14 Mbit/s link |
| Reply time while copying files over that slow link | 39 ms typical, 60 ms at worst |

The test client ran on the same laptop, so these leave out the real network and the Mac's screen. **They have not
been compared side by side with other apps**, so they show that Deskwire adds little delay, not that it beats
anything. `testclient` and `bench` let you measure it yourself.

## Install

Get both files from the [Releases page](https://github.com/inimicalx2193/deskwire/releases/latest).

**On Windows** (10 or 11, 64-bit), run `Deskwire-Setup.exe`. It is not signed with a paid certificate, so
Windows may say it "protected your PC": choose **More info**, then **Run anyway**. When Windows asks about
network access, allow it for the kind of network you use, private or public.

**On the Mac** (Apple silicon or Intel, macOS 11 or later), open `Deskwire.dmg` and drag Deskwire to
Applications. macOS blocks it the first time: open it once, then go to **System Settings > Privacy &
Security** and choose **Open Anyway**. Allow local network access when it asks.

**To connect them**, click **Pair a device** in Deskwire on Windows. On the Mac, enter the address and code it
shows. You only need to do this once. If the Windows computer no longer recognises the Mac, the Mac asks for a new
code by itself. To pair with another computer, choose **Forget This Computer and Quit** under the Deskwire icon in
the Mac's menu bar.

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

### Task Manager, admin prompts and the lock screen

Windows does not let ordinary programs control these. To use them from the Mac, tick **Also control Task Manager,
admin prompts and the lock screen** in Deskwire on Windows, at that computer. Windows asks for permission, and you
pair the Mac again, once.

This adds a Windows service that has full rights over the computer and starts with it, even before anyone signs
in. **A paired Mac can then approve admin prompts**, so pair only devices you trust. Closing Deskwire on Windows no
longer stops connections; untick the option to remove the service.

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

- Without the option above, admin prompts and the lock screen cannot be seen or controlled, and Windows ignores the
  Mac while a window that runs as administrator is in front. The Mac shows a message in these cases.
- Ctrl+Alt+Del cannot be sent.
- Only the first display is shared. No sound. The clipboard carries plain text and files, not pictures.
- Windows "N" editions need Microsoft's Media Feature Pack.
- Pointers that invert the colours beneath them, such as the text cursor, are drawn in white or black to suit the
  background.

### Remove it

On Windows, uninstall Deskwire in Settings. On the Mac, quit it and move it to the Trash. Both keep their keys
in a `.deskwire` folder in your home folder; delete that too to forget all pairings.

## Security

Everything goes over one TCP connection to port 47800, encrypted with the Noise protocol. Windows ignores
addresses outside the local network.

The optional service runs with the system's rights, network connection included. Its program, keys and list of paired
devices are where only administrators can change them, and pairing a device with it needs an administrator. This
keeps other programs on the computer from using Deskwire to gain rights. It uses the
clipboard and copied files with only the signed-in user's rights.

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
    installer\test-service.ps1 -Bin <the same> -Work <the same>    # as administrator; adds and removes the service
    bench\test-files.ps1 -Bin <the same> -Work <the same>    # copies files both ways; -Helper does it as the service does
    bench\test-pointer.ps1 -Bin <the same> -Work <the same>    # checks the text cursor's colour
    bench\test-stuck-keys.ps1 -Bin <the same> -Work <the same>    # after run.ps1, which makes its keys
    cargo test -- --ignored    # also tests the video encoder

**To release**, set the version in `host/Cargo.toml` and `mac/Cargo.toml`, run `cargo check` to update
`Cargo.lock`, and push a tag such as `v0.1.0`. GitHub builds both downloads and makes a draft release to check
and publish.

## Licence

[MIT](LICENSE). The libraries it uses are listed in [THIRD-PARTY.txt](THIRD-PARTY.txt).

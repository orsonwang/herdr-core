# Mobile compatibility in the orsonwang fork

This branch is based on v0.1.23. Both the SSH-side `herdr-core connect` executable and the running core must contain this patch. No changes are needed to the Android APK. Test with an isolated core before replacing a running installation.

## Configuration

None is needed. A viewer that signs in over SSH from a Tailscale IPv4 address (100.64.0.0/10) to this computer's own Tailscale address gets everything below. To turn it off, put this in the host's `~/.config/herdr-core/config.toml` and reconnect:

```toml
mobile = false
```

It is also off while that file has a mistake in it; the core's log says so. Turn it off on a computer whose own network, not Tailscale, uses 100.64.0.0/10, as some providers do: file links would cross that network unencrypted.

The SSH process needs both addresses in `SSH_CONNECTION`. This matches device addresses, so all non-core viewers connecting from them receive the compatibility stream. Other computers that list this machine connect as a core and are not affected. File links go only to viewers that signed in over SSH, and each opens only on the device it was made for. A proxy that rewrites the source can prevent a match. Connections from other addresses keep their original bytes. Relayed terminals on other machines are outside this implementation.

## Size

The phone app drops its connection in the background and reconnects when it is opened again. Its open terminal then takes the phone's size at once. The app connects to each machine it lists directly, so each machine needs this patch itself. A computer that reconnects after a dropped line still waits until it is used, as upstream. Typing on the computer gives it its size back.

## Images

Open a live terminal on the phone and run this on the connected host with a small PNG and Kitty's kitten installed.

```sh
kitten icat --transfer-mode=stream --unicode-placeholder /path/to/test.png
```

The filter converts explicit rectangular virtual placements with image ID, columns and rows into direct placements at the first cell. It handles the RGB image ID and optional high byte. On reconnect and other full repaints, the paint reuses complete inline uploads captured by this core. The in-memory cache holds up to 32 completed uploads totaling 2 MiB per live terminal, plus one in-progress transfer of up to 2 MiB. When a program clears the screen or uploads a drawn image again, as Claude Code does on a resize, the viewer gets a repaint, because direct placements do not survive that. Old uploads, files referenced by path and pixels from before a core restart cannot be recovered. Redraw those images after connecting. Partial scrolling, cropped or overlapping placements, omitted coordinates and multiple placements of one image can differ from desktop rendering.

## File links

A phone must be able to reach the host's dynamic TCP port via Tailscale. The listener binds the address that the phone signed in to and checks the peer IP. An address match is not proof of the device's operating system or identity. Use a trusted tailnet and restrict access with network policy.

Only agents' files are linked: in a terminal whose program reports its status (OSC 7501), as Claude Code, Codex and agy do. What a shell or another program prints stays as it is.

An agent mentions a path, such as `/home/me/report.pdf`, `~/report.pdf` or `docs/report.pdf`, anywhere in a line. A mobile viewer sees the same text, and the path itself opens the file in the phone browser (an OSC 8 hyperlink to a plain HTTP URL). HTTP runs inside the Tailscale tunnel. An agent's own `file://` link (OSC 8) opens its file the same way, whatever its text.

There is no list of shared folders: a link opens a file in any folder that the core's user can read, through symlinks too, if it is up to 16 MiB and in one of the formats below. A phone that gets links has signed in over SSH as that user and can read those files anyway. Any path on an agent's screen can create a link, also one in a file or command output it shows, and nothing else does: nothing lists a folder. The file only ever goes to the phone that shows the link, when it is opened there. Files are checked and read when requested, so a missing file returns 404 and changed content can be served.

A relative path means the folder the terminal's program works in, or was started in. It may not hold spaces. In an absolute path, only the file name may. Plain-text paths with a hidden file or folder in them (`.git/a.md`) are not linked, nor are files right below `/`; a `file://` link opens those too. Formats include PNG, JPEG, GIF, WebP, PDF, Word (docx), PowerPoint (pptx), Excel (xlsx), plain text, Markdown, CSV, logs and JSON. The browser previews what it can and downloads the rest under the original file name. Links work until the connection ends, and each connection retains up to 1024. A download that has begun by then goes on for up to two minutes. Repainting the screen, as on reconnect, links its visible paths again. A path that the program itself breaks over full rows, as agents do on a narrow screen, is linked too, except where it breaks at a space in the name or draws a border around it.

## Verification

Use the Rust version pinned by CI, Zig 0.16.0 and the pinned Ghostty submodule. Run `cargo test --locked -p herdr-core --lib mobile::` and `cargo test --locked -p herdr-core --test m0 mobile_connect`. The second test starts an isolated PTY and compares simultaneous raw desktop and translated SSH viewer streams. No phone credentials or machine-specific paths are required.

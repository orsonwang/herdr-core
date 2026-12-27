# Mobile compatibility in the orsonwang fork

This branch is based on v0.1.23. Both the SSH-side `herdr-core connect` executable and the running core must contain this patch. No changes are needed to the Android APK. Test with an isolated core before replacing a running installation.

## Configuration

Put the settings in the host's `~/.config/herdr-core/config.toml` and reconnect. Replace the computer's address and the paths.

```toml
mobile_peer = "100.64.0.0/10"   # every Tailscale device, or one phone's address
mobile_bind = "100.64.1.3"   # computer
mobile_share = ["/home/me/mobile-exports", "/home/me/projects"]   # or one path
```

Use only `mobile_peer` for image translation and the size on return. Omit all three keys and every viewer gets the original stream (the image cache below is kept either way). The SSH process needs the original source in `SSH_CONNECTION`. This matches device addresses, so all non-core viewers connecting from them receive the compatibility stream. Other computers that list this machine connect as a core and are not affected. File links go only to viewers that signed in over SSH, and each opens only on the device it was made for. A proxy that rewrites the source can prevent a match. Connections from addresses outside `mobile_peer` keep their original bytes. Relayed terminals on other machines are outside this implementation.

## Size

The phone app drops its connection in the background and reconnects when it is opened again. Its open terminal then takes the phone's size at once. The app connects to each machine it lists directly, so a machine needs this patch and `mobile_peer` itself. A computer that reconnects after a dropped line still waits until it is used, as upstream. Typing on the computer gives it its size back.

## Images

Open a live terminal on the phone and run this on the connected host with a small PNG and Kitty's kitten installed.

```sh
kitten icat --transfer-mode=stream --unicode-placeholder /path/to/test.png
```

The filter converts explicit rectangular virtual placements with image ID, columns and rows into direct placements at the first cell. It handles the RGB image ID and optional high byte. On reconnect and other full repaints, the paint reuses complete inline uploads captured by this core. The in-memory cache holds up to 32 completed uploads totaling 2 MiB per live terminal, plus one in-progress transfer of up to 2 MiB. When a program clears the screen or uploads a drawn image again, as Claude Code does on a resize, the viewer gets a repaint, because direct placements do not survive that. Old uploads, files referenced by path and pixels from before a core restart cannot be recovered. Redraw those images after connecting. Partial scrolling, cropped or overlapping placements, omitted coordinates and multiple placements of one image can differ from desktop rendering.

## File links

Share folders whose files the phone may read, such as the one your agents work in. Folders below them are included. The addresses must be in 100.64.0.0/10 and a phone must be able to reach the host's dynamic TCP port via Tailscale. The listener binds the configured address and checks the peer IP. An address match is not proof of the device's operating system or identity. Use a trusted tailnet and restrict access with network policy.

Only agents' files are linked: in a terminal whose program reports its status (OSC 7501), as Claude Code, Codex and agy do. What a shell or another program prints stays as it is.

An agent mentions an absolute path, such as `/home/me/mobile-exports/report.pdf`, anywhere in a line. A mobile viewer sees the same text, and the path itself opens the file in the phone browser (an OSC 8 hyperlink to a plain HTTP URL). HTTP runs inside the Tailscale tunnel. Any path on an agent's screen can create a link, also one in a file or command output it shows, and nothing else does: nothing lists a folder. Files are checked and read when requested, so a missing file returns 404 and changed content can be served. Do not share a directory writable by untrusted users.

An agent's own `file://` link (OSC 8) is trusted: it opens a file of up to 16 MiB in one of the formats below from any folder that the core's user can read, hidden ones and symlinks included. The file only ever goes to the phone that shows the link, when it is opened there.

For paths in plain text, hidden files and folders, symlinks and files over 16 MiB are excluded, and so are folders with a space in their name. A relative path such as `docs/report.pdf` or `report.pdf` means the folder the terminal's program works in, or was started in, and opens if that is in a shared folder. It may not hold spaces. Formats include PNG, JPEG, GIF, WebP, PDF, Word (docx), PowerPoint (pptx), Excel (xlsx), plain text, Markdown, CSV, logs and JSON. The browser previews what it can and downloads the rest under the original file name. Links work until the connection ends, and each connection retains up to 1024. Repainting the screen, as on reconnect, links its visible paths again. A path that starts with `~/` works too when a shared folder is in the home directory. So are the agent's own links, whatever their text. A path that the program itself breaks over full rows, as agents do on a narrow screen, is linked too, except where it breaks at a space in the name or draws a border around it.

## Verification

Use the Rust version pinned by CI, Zig 0.16.0 and the pinned Ghostty submodule. Run `cargo test --locked -p herdr-core --lib mobile::` and `cargo test --locked -p herdr-core --test m0 mobile_connect`. The second test starts an isolated PTY and compares simultaneous raw desktop and translated SSH viewer streams. No phone credentials or machine-specific paths are required.

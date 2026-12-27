# Mobile compatibility in the orsonwang fork

This branch is based on v0.1.23. Both the SSH-side `herdr-core connect` executable and the running core must contain this patch. No changes are needed to the Android APK. Test with an isolated core before replacing a running installation.

## Configuration

Put the settings in the host's `~/.config/herdr-core/config.toml` and reconnect. Replace the example IPv4 addresses and path.

```toml
mobile_peer = "100.64.1.2"   # phone
mobile_bind = "100.64.1.3"   # computer
mobile_share = ["/home/me/mobile-exports", "/home/me/projects"]   # or one path
```

Use only `mobile_peer` for image translation. Omit all three keys and every viewer gets the original stream (the image cache below is kept either way). The SSH process needs the original source in `SSH_CONNECTION`. This matches a device address, so all non-core viewers connecting from that address receive the compatibility stream. A proxy that rewrites the source can prevent a match. Connections from a desktop on a different address keep their original bytes. Relayed terminals on other machines are outside this implementation.

## Images

Open a live terminal on the phone and run this on the connected host with a small PNG and Kitty's kitten installed.

```sh
kitten icat --transfer-mode=stream --unicode-placeholder /path/to/test.png
```

The filter converts explicit rectangular virtual placements with image ID, columns and rows into direct placements at the first cell. It handles the RGB image ID and optional high byte. On reconnect and other full repaints, the paint reuses complete inline uploads captured by this core. The in-memory cache holds up to 32 completed uploads totaling 2 MiB per live terminal, plus one in-progress transfer of up to 2 MiB. When a program clears the screen or uploads a drawn image again, as Claude Code does on a resize, the viewer gets a repaint, because direct placements do not survive that. Old uploads, files referenced by path and pixels from before a core restart cannot be recovered. Redraw those images after connecting. Partial scrolling, cropped or overlapping placements, omitted coordinates and multiple placements of one image can differ from desktop rendering.

## File links

Share folders whose files the phone may read, such as the one your agents work in. Folders below them are included. Both addresses must be in 100.64.0.0/10 and the phone must be able to reach the host's dynamic TCP port via Tailscale. The listener binds the configured address and checks the peer IP. An address match is not proof of the device's operating system or identity. Use a trusted tailnet and restrict access with network policy.

Print an absolute path, such as `echo /home/me/mobile-exports/report.pdf`, anywhere in a line. A mobile viewer sees the same text, and the path itself opens the file in the phone browser (an OSC 8 hyperlink to a plain HTTP URL). HTTP runs inside the Tailscale tunnel. A path printed by any program in a terminal can create a link, and only such a path does: nothing lists a folder or opens a file whose path was not shown. Files are checked and read when requested, so a missing file returns 404 and changed content can be served. Do not share a directory writable by untrusted users.

Hidden files and folders, symlinks and files over 16 MiB are excluded, and so are folders with a space in their name. Relative paths are not linked. Formats include PNG, JPEG, GIF, WebP, PDF, Word (docx), PowerPoint (pptx), Excel (xlsx), plain text, Markdown, CSV, logs and JSON. The browser previews what it can and downloads the rest under the original file name. Links work until the connection ends, and each connection retains up to 256. Repainting the screen, as on reconnect, links its visible paths again. A path that starts with `~/` works too when a shared folder is in the home directory. A program's own `file://` link to an exported file, such as agy's shortened `m/report.pdf`, opens the same way, and a repaint finds up to 64 of them again by their text. A path that the program itself breaks over full rows, as agents do on a narrow screen, is linked too, except where it breaks at a space in the name or draws a border around it.

## Verification

Use the Rust version pinned by CI, Zig 0.16.0 and the pinned Ghostty submodule. Run `cargo test --locked -p herdr-core --lib mobile::` and `cargo test --locked -p herdr-core --test m0 mobile_connect`. The second test starts an isolated PTY and compares simultaneous raw desktop and translated SSH viewer streams. No phone credentials or machine-specific paths are required.

# Mobile compatibility in the orsonwang fork

This branch is based on v0.1.23. Both the SSH-side `herdr-core connect` executable and the running core must contain this patch. No changes are needed to the Android APK. Test with an isolated core before replacing a running installation.

## Configuration

Put the settings in the host's `~/.config/herdr-core/config.toml` and reconnect. Replace the example IPv4 addresses and path.

```toml
mobile_peer = "100.64.1.2"   # phone
mobile_bind = "100.64.1.3"   # computer
mobile_share = "/home/me/mobile-exports"
```

Use only `mobile_peer` for image translation. Omit all three keys for upstream behavior. The SSH process needs the original source in `SSH_CONNECTION`. This matches a device address, so all non-core viewers connecting from that address receive the compatibility stream. A proxy that rewrites the source can prevent a match. Connections from a desktop on a different address keep their original bytes. Relayed terminals on other machines are outside this implementation.

## Images

Open a live terminal on the phone and run this on the connected host with a small PNG and Kitty's kitten installed.

```sh
kitten icat --transfer-mode=stream --unicode-placeholder /path/to/test.png
```

The filter converts explicit rectangular virtual placements with image ID, columns and rows into direct placements at the first cell. It handles the RGB image ID and optional high byte. On reconnect and other full repaints, the paint reuses complete inline uploads captured by this core. The in-memory cache holds up to 32 completed uploads totaling 2 MiB per live terminal, plus one in-progress transfer of up to 2 MiB. Old uploads, files referenced by path and pixels from before a core restart cannot be recovered. Redraw those images after connecting. Partial scrolling, cropped or overlapping placements, omitted coordinates and multiple placements of one image can differ from desktop rendering.

## File links

Use a dedicated, trusted export directory. Only put files there that the phone may read. Both addresses must be in 100.64.0.0/10 and the phone must be able to reach the host's dynamic TCP port via Tailscale. The listener binds the configured address and checks the peer IP. An address match is not proof of the device's operating system or identity. Use a trusted tailnet and restrict access with network policy.

Print an absolute path on its own line, such as `echo /home/me/mobile-exports/report.pdf`. A mobile viewer gets a plain HTTP URL after the line. Open it in the phone browser. HTTP runs inside the Tailscale tunnel. A path printed by any program can create a link. Files are checked and read when requested, so a missing file returns 404 and changed content can be served. Do not use a directory writable by untrusted users.

Only direct children are supported. Hidden files, symlinks, subdirectories and files over 16 MiB are excluded. Formats include PNG, JPEG, GIF, WebP, PDF, Word (docx), PowerPoint (pptx), Excel (xlsx), plain text, Markdown, CSV, logs and JSON. The browser previews what it can and downloads the rest under the original file name. Links expire after five minutes or when the connection ends. Each connection retains up to 32 links. A duplicate path is suppressed until its link expires. Links are limited to 41 ASCII characters for portrait mode. When the screen is painted again (a reconnect, a size change or a viewer that fell behind), up to three visible file paths receive links just below the content. On a full screen they temporarily cover the bottom rows. Full-screen programs may overwrite the inserted URL or move the cursor when an extra line appears. Printed paths without a newline do not trigger a link.

## Verification

Use the Rust version pinned by CI, Zig 0.16.0 and the pinned Ghostty submodule. Run `cargo test --locked -p herdr-core --lib mobile::` and `cargo test --locked -p herdr-core --test m0 mobile_connect`. The second test starts an isolated PTY and compares simultaneous raw desktop and translated SSH viewer streams. No phone credentials or machine-specific paths are required.

### Development verification

On Linux, an isolated v0.1.23-based server and a framed client using a simulated SSH source were tested with a live PTY. An actual `kitten icat --unicode-placeholder --transfer-mode=stream` run emitted one direct placement and no U+10EEEE cells after translation. A connected Android device fetched the temporary URLs over Tailscale. The text and PNG responses matched the original files byte for byte. Firefox on Android also displayed the expected text and PNG using the generated URLs. ADB launched the browser. The installed Android app was tested separately with a live terminal and a 41-column viewport.

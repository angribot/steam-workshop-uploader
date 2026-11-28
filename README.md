# steam-workshop-uploader

Update an existing Steam Workshop item from a SteamCMD-style
VDF file through `ISteamUGC`.

Steam must be running and logged in to the account that owns the Workshop item.
The VDF must contain valid non-zero `appid` and `publishedfileid` fields.
The uploader uses the App ID from the VDF.

Steamworks registers the uploader as a running game. If the same account is
already running a game on another computer, Steam signs this computer out.
Before initializing Steamworks, the uploader therefore sends a Steam LAN
discovery broadcast (UDP 27036). It exits without touching Steam if another
computer on the LAN reports the same account with a game running, or if the
local Steam client does not answer with a signed-in account. Computers outside
the LAN, or with Steam's LAN discovery blocked, are not detected.

Build the executable and make it available in the local `PATH`:

```sh
cargo build --release
```

Show usage information with:

```sh
steam-workshop-uploader --help
```

Run it with exactly one VDF path:

```sh
steam-workshop-uploader /path/to/item.vdf
```

The VDF uses the `workshopitem` root. It may contain `contentfolder`,
`previewfile`, `title`, `description`, `visibility`, `metadata`, `tags`, and
`changenote`. Missing fields are not changed; an explicitly empty field is
passed to Steam as empty. `visibility` uses Steam's numeric values (`0` public,
`1` friends-only, `2` private, `3` unlisted).

## Development

The pre-commit hook runs `cargo fmt --check`, `cargo clippy` with warnings
denied, and `cargo test`. Enable it once per clone:

```sh
git config core.hooksPath .githooks
```

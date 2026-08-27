# steam-workshop-tagger

Replace the tags of an existing Steam Workshop item through `ISteamUGC::SetItemTags`.

Steam must be running and logged in to the account that owns the Workshop item.

Show usage information with:

```sh
cargo run -- --help
```

`-h` is also supported. The first two arguments are the app ID and Workshop item ID; all remaining arguments are replacement tags.

```sh
cargo run --release -- \
  322330 \
  2521851770 \
  utility \
  all_clients_require_mod \
  version:4.2.7
```

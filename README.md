# Prism Plugins

WASM plugins for [Prism](https://github.com/mpsa18/prism), an
industrial automation platform.

This repository currently contains:

- `device-plugin-pamas` — PAMAS S40 particle counter device driver
  (ABI `prism:device@0.1`), open source.

The device ABI and Rust SDK come from
[`prism-sdk`](https://github.com/mpsa18/prism-sdk); this repository no longer
vendors copies of them.

## Artifacts

Open-source plugins are published as source and as a prebuilt `.wasm` attached
to GitHub Releases. Tagged releases build the workspace and upload every
`.wasm` with `SHA256SUMS`; building locally is only needed to change a plugin.

Closed, critical plugins (for example `prism-pid`) are distributed as a
prebuilt `.wasm` only; their source is not public. `prism-pid` is not included
in this repository yet.

## Build

```bash
rustup target add wasm32-wasip2
cargo test -p device-plugin-pamas
cargo build -p device-plugin-pamas --target wasm32-wasip2 --release
```

The artifact is:

```text
target/wasm32-wasip2/release/device_plugin_pamas.wasm
```

## Install

Copy the artifact and its signed manifest into the Prism instance:

```text
<instance>/plugins/pamas_s40/device_plugin_pamas.wasm
<instance>/plugins/pamas_s40/device_plugin_pamas.manifest.json
```

The device configuration references it as:

```toml
[device.wasm]
module = "pamas_s40/device_plugin_pamas.wasm"
```

## ABI and SDK sync

The plugin implements `prism:device@0.1`. The SDK dependency is pinned to a
`prism-sdk` tag; when the ABI or the host imports change, update that tag
together with the plugin.

## License

See [LICENSE](LICENSE).

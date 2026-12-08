# Prism Plugins

Public WASM plugins for [Prism](https://github.com/mpsa18/prism), an
industrial automation platform.

This repository currently contains:

- `device-plugin-pamas` — PAMAS S40 particle counter device driver
  (ABI `prism:device@0.1`).

`device-sdk` and `device-wit` are vendored copies of the Prism device-plugin
SDK and WIT contract. They keep this repository self-contained: no git
dependencies, submodules or a private registry are needed to build it.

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

The plugin implements `prism:device@0.1`. When the ABI or the host imports
change in the Prism core, update the vendored `crates/device-wit` and
`crates/device-sdk` copies together with the plugin.

## License

See [LICENSE](LICENSE).

# GPUI desktop integration

Build the Debian preview on the target Debian or Ubuntu architecture. The package declares the glibc version required by the executable.

```sh
cargo +1.95.0 build --release --locked --manifest-path crates/wondershot-gpui/Cargo.toml
packaging/gpui/build-deb.sh crates/wondershot-gpui/target/release/wondershot-gpui artifacts/wondershot-gpui.deb
```

The package includes the launcher, app icons, and a `wondershot://` handler for Microsoft browser callbacks. Run `wondershot-gpui --install-desktop` to make GPUI the active handler for the current account when both WonderShot builds are installed. This command also supports unpackaged Linux builds.

The macOS bundle and Windows installer still need native signing and protocol registration before release cutover.

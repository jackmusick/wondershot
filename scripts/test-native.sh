#!/usr/bin/env bash
set -euo pipefail
native_repo="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
native_features=()
if [[ "$(uname -s)" == Darwin ]]; then
  # Compile shaders through the system Metal runtime for local development;
  # release packaging still compiles and verifies its embedded Metal library.
  native_features=(--features runtime-shaders)
  native_swift_bin="$(xcrun --find swift)"
  for native_swift_libs in "$(dirname "$native_swift_bin")/../lib/swift/macosx" /Applications/Xcode.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr/lib/swift/macosx; do
    if [[ -f "$native_swift_libs/libswiftCompatibilityConcurrency.a" ]]; then
      export LIBRARY_PATH="$native_swift_libs${LIBRARY_PATH:+:$LIBRARY_PATH}"
      break
    fi
  done
  export DYLD_FALLBACK_LIBRARY_PATH="/usr/lib/swift${DYLD_FALLBACK_LIBRARY_PATH:+:$DYLD_FALLBACK_LIBRARY_PATH}"
fi
exec cargo test --locked --manifest-path "$native_repo/crates/wondershot-gpui/Cargo.toml" "${native_features[@]}" "$@"

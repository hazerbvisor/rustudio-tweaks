# Build Rustudio for iPhone and iPad

From the Rustudio app repository on Linux, run

```bash
./tools/ios/bundle-linux.sh
```

The script prints the absolute path and SHA-256 of
`target/ios-linux/Rustudio-<version>-ios-arm64-unsigned.ipa`.
It builds the current working tree, including local edits. A successful rebuild
replaces that version's IPA. It leaves any copies in Downloads alone.

This is a physical device build for iOS 15 or later. It needs a signing
certificate and provisioning profile before installation. The build does
not sign, upload, install, or use an Apple account.

## Repeat builds

Keep `target/ios-linux/`. Cargo reuses release dependencies and the script
caches the Swift bridge. Each run links the app and packages fresh icons,
plugins and API data. No Xcode archive extraction or running simulator is
needed. The Linux package uses the system launch screen. The macOS build
uses the storyboard in this directory.

Set `IOS_BUILD_NUMBER` or `IOS_BUNDLE_ID` to override the defaults of `1` and
`io.github.rippelz.rustudio`. For example, run

```bash
IOS_BUILD_NUMBER=2 ./tools/ios/bundle-linux.sh
```

If an SDK or compiler update causes stale build errors, move
`target/ios-linux/` aside and rebuild. Save any IPA you want to keep first.

## First setup on another Linux machine

Use Bash, flock, Python 3.11+, Rust and Cargo, Clang/LLVM, LLD, ImageMagick
7 and x86sim. This build was tested with Xcode 27.2 and Swift 6.4.3.
Check `x86sim dev status` first. On a new machine install missing components
with your own Xcode archive.

```bash
rustup target add aarch64-apple-ios
x86sim dev setup swift
x86sim dev setup sdk --xip "$HOME/Downloads/Xcode_27.2.xip"
```

The script looks for x86sim's tools in `~/.local/share/x86sim-dev`.
Set `X86SIM_DEV_HOME` if you installed them elsewhere. The SDK must include
the device headers, compiler runtime and actool. The simulator runtime alone
doesn't supply these.

## Verification

The script checks the ARM64 iOS executable, packaged resources, executable
permissions and ZIP integrity before replacing the output. To run additional
offline checks, use the printed path with `x86sim dev ship validate <path>`.
For this unsigned build, expect two failures for the missing code signature
and embedded provisioning profile. Investigate any other failures.
A successful package check does not establish that the app runs on a phone.

For the macOS workflow run `./tools/ios/bundle.sh` for an IPA or
`./tools/ios/bundle.sh --sim` for a simulator app.

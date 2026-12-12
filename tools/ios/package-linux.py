"""Link and package the device library built by bundle-linux.sh."""

import hashlib
import json
import os
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import tomllib
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
IOS = ROOT / "tools/ios"
OUT = ROOT / "target/ios-linux"
SDK = Path(os.environ["SDKROOT"])
PLATFORM = SDK.parents[1]
TC = SDK.parents[4] / "Toolchains/XcodeDefault.xctoolchain/usr"
MIN_OS = os.environ["IPHONEOS_DEPLOYMENT_TARGET"]
DEV = Path(sys.argv[1])
SWIFT = DEV / "swift/usr"
FRONTEND = DEV / "swift-frontend/usr/bin/swift-frontend"
TARGET = f"arm64-apple-ios{MIN_OS}"


def run(*args):
    subprocess.run(args, check=True)


def compile_bridge(build):
    # Cache the single Swift compilation, including SDK and compiler identity.
    source = IOS / "Sources/IosBridge.swift"
    obj = OUT / "bridge.o"
    stamp = OUT / "bridge.key"
    cmd = [
        SWIFT / "bin/swiftc",
        "-driver-use-frontend-path",
        FRONTEND,
        "-resource-dir",
        TC / "lib/swift",
        "-Xcc",
        f"-I{TC}/lib/swift",
        "-target",
        TARGET,
        "-sdk",
        SDK,
        "-swift-version",
        "5",
        "-parse-as-library",
        "-module-name",
        "Rustudio",
        "-O",
        "-c",
        source,
    ]
    key = hashlib.sha256(
        source.read_bytes() + repr((cmd, build, FRONTEND.stat().st_mtime_ns)).encode()
    ).hexdigest()
    if not obj.exists() or not stamp.exists() or stamp.read_text() != key:
        print("Compiling Swift bridge", flush=True)
        run(*cmd, "-o", OUT / "bridge-new.o")
        (OUT / "bridge-new.o").replace(obj)
        stamp.write_text(key)
    return obj


def link(app, sdk_version, bridge):
    main = OUT / "main.o"
    run(
        "clang",
        "-target",
        TARGET,
        "-isysroot",
        SDK,
        "-fobjc-arc",
        "-O2",
        "-c",
        IOS / "Sources/main.m",
        "-o",
        main,
    )
    frameworks = re.findall(
        r"- sdk: (\w+)\.framework", (IOS / "project.yml").read_text()
    )
    (runtime,) = (TC / "lib/clang").glob("[0-9][0-9]/lib/darwin/libclang_rt.ios.a")
    run(
        "ld64.lld",
        "-arch",
        "arm64",
        "-platform_version",
        "ios",
        MIN_OS,
        sdk_version,
        "-syslibroot",
        SDK,
        f"-L{SDK}/usr/lib/swift",
        f"-L{TC}/lib/swift/iphoneos",
        "-dead_strip",
        "-no_adhoc_codesign",
        "-x",
        "-rpath",
        "/usr/lib/swift",
        "-rpath",
        "@executable_path/Frameworks",
        "-o",
        app / "Rustudio",
        main,
        bridge,
        OUT / "cargo/aarch64-apple-ios/release/librustudio_ios.a",
        *(arg for name in frameworks for arg in ("-framework", name)),
        "-lSystem",
        "-lobjc",
        "-lc++",
        "-lz",
        "-liconv",
        "-lresolv",
        "-lsqlite3",
        runtime,
    )


def compile_icons(stage, app):
    catalog = stage / "Assets.xcassets"
    icons = catalog / "AppIcon.appiconset"
    icons.mkdir(parents=True)
    info = {"info": {"author": "xcode", "version": 1}}
    (catalog / "Contents.json").write_text(json.dumps(info))
    info["images"] = [
        {
            "filename": "AppIcon.png",
            "idiom": "universal",
            "platform": "ios",
            "size": "1024x1024",
        }
    ]
    (icons / "Contents.json").write_text(json.dumps(info))
    run(
        "magick",
        ROOT / "assets/icons/rustudio-1024.png",
        "-background",
        "#1c1d22",
        "-alpha",
        "remove",
        "-alpha",
        "off",
        "-strip",
        f"PNG24:{icons}/AppIcon.png",
    )
    partial = stage / "icons.plist"
    run(
        PLATFORM / "usr/bin/actool",
        "--compile",
        app,
        "--platform",
        "iphoneos",
        "--minimum-deployment-target",
        MIN_OS,
        "--target-device",
        "iphone",
        "--target-device",
        "ipad",
        "--app-icon",
        "AppIcon",
        "--output-partial-info-plist",
        partial,
        catalog,
    )
    return plistlib.loads(partial.read_bytes())


def archive(stage, app, output):
    # Require MH_EXECUTE for ARM64, LC_BUILD_VERSION for physical iOS and LC_MAIN.
    data = (app / "Rustudio").read_bytes()
    magic, cpu, _, kind, count = struct.unpack_from("<5I", data)
    commands = {}
    pos = 32
    for _ in range(count):
        cmd, size = struct.unpack_from("<II", data, pos)
        commands[cmd] = data[pos : pos + size]
        pos += size
    if (
        (magic, cpu, kind) != (0xFEEDFACF, 0x100000C, 2)
        or 0x32 not in commands
        or struct.unpack_from("<I", commands[0x32], 8)[0] != 2
        or 0x80000028 not in commands
        or 0x1D in commands
    ):
        raise ValueError("Expected an unsigned ARM64 iOS device executable")
    tmp = stage / output.name
    with zipfile.ZipFile(tmp, "w", compression=zipfile.ZIP_DEFLATED) as ipa:
        for path in sorted(app.rglob("*")):
            if path.is_symlink():
                raise ValueError(f"Unexpected symlink in app: {path}")
            if path.is_file():
                ipa.write(path, path.relative_to(stage))
    with zipfile.ZipFile(tmp) as ipa:
        prefix = "Payload/Rustudio.app/"
        if ipa.testzip() or not (
            ipa.getinfo(prefix + "Rustudio").external_attr >> 16 & 0o111
        ):
            raise ValueError("Corrupt IPA or missing executable permissions")
        for name in ("Info.plist", "Assets.car", "api-dump.json"):
            if not ipa.getinfo(prefix + name).file_size:
                raise ValueError(f"Empty resource: {name}")
    tmp.replace(output)
    print(
        f"Unsigned IPA: {output}\nSHA-256: {hashlib.sha256(output.read_bytes()).hexdigest()}"
    )


def main():
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"][
        "version"
    ]
    system = plistlib.loads(
        (SDK / "System/Library/CoreServices/SystemVersion.plist").read_bytes()
    )
    sdk_version = system["ProductVersion"]
    build = system["ProductBuildVersion"]
    xcode = subprocess.check_output(["xcodebuild", "-version"], text=True).splitlines()
    major, minor, patch = (xcode[0].split()[-1].split(".") + ["0"])[:3]
    os.environ["LD_LIBRARY_PATH"] = os.pathsep.join(
        map(
            str,
            [
                SWIFT / "lib/swift/linux",
                SWIFT / "lib",
                Path.home() / ".local/lib/curses-narrow-compat",
            ],
        )
    )
    bridge = compile_bridge(build)
    with tempfile.TemporaryDirectory(dir=OUT) as tmp:
        stage = Path(tmp)
        app = stage / "Payload/Rustudio.app"
        app.mkdir(parents=True)
        link(app, sdk_version, bridge)
        info = plistlib.loads((IOS / "Info.plist").read_bytes())
        # Use the system launch screen instead of requiring Xcode's storyboard compiler.
        info.pop("UILaunchStoryboardName", None)
        info.update(
            CFBundleExecutable="Rustudio",
            CFBundleName="Rustudio",
            CFBundleIdentifier=os.getenv("IOS_BUNDLE_ID", "io.github.rippelz.rustudio"),
            CFBundleShortVersionString=re.split("[-+]", version)[0],
            CFBundleVersion=os.getenv("IOS_BUILD_NUMBER", "1"),
            UIDeviceFamily=[1, 2],
            CFBundleSupportedPlatforms=["iPhoneOS"],
            MinimumOSVersion=MIN_OS,
            UILaunchScreen={},
            DTPlatformName="iphoneos",
            DTSDKName=f"iphoneos{sdk_version}",
            DTPlatformVersion=sdk_version,
            DTPlatformBuild=build,
            DTSDKBuild=build,
            DTCompiler="com.apple.compilers.llvm.clang.1_0",
            DTXcode=f"{major}{minor}{patch}",
            DTXcodeBuild=xcode[1].split()[-1],
        )
        info.update(compile_icons(stage, app))
        if "$(" in str(info):
            raise ValueError("Unresolved build variable in Info.plist")
        (app / "Info.plist").write_bytes(plistlib.dumps(info, fmt=plistlib.FMT_BINARY))
        shutil.copyfile(ROOT / "api-dump.json", app / "api-dump.json")
        if (ROOT / "plugins").is_dir():
            shutil.copytree(ROOT / "plugins", app / "plugins", symlinks=True)
        archive(stage, app, OUT / f"Rustudio-{version}-ios-arm64-unsigned.ipa")


if __name__ == "__main__":
    main()

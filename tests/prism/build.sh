#!/usr/bin/env bash
# Builds the Prism test programs: $1 = output dir. Needs clang and ld64.lld (shipped with rustup's toolchain).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); out=${1:?output dir}; mkdir -p "$out"
ld=${LD64:-$(dirname "$(rustc +1.97.1 --print target-libdir)")/bin/gcc-ld/ld64.lld}
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fno-stack-protector -c "$here/hello.c" -o "$out/hello_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem "$out/hello_$a.o" -o "$out/hello_$a" -no_fixup_chains
done
# An app bundle whose executable loads a dylib from Contents/Frameworks through @rpath.
for a in x86_64 arm64; do
    app=$out/Greet_$a.app/Contents; mkdir -p "$app/MacOS" "$app/Frameworks"
    clang -target $a-apple-macos11 -O1 -c "$here/greet.c" -o "$out/greet_$a.o"
    clang -target $a-apple-macos11 -O1 -c "$here/app.c" -o "$out/app_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -dylib -install_name @rpath/libgreet.dylib -L"$here" -lSystem "$out/greet_$a.o" -o "$app/Frameworks/libgreet.dylib"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem "$out/app_$a.o" "$app/Frameworks/libgreet.dylib" -rpath @executable_path/../Frameworks -o "$app/MacOS/Greet_$a"
done
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fno-stack-protector -c "$here/spawn.c" -o "$out/spawn_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem "$out/spawn_$a.o" -o "$out/spawn_$a" -no_fixup_chains
done
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fobjc-arc -fno-stack-protector -c "$here/objc.m" -o "$out/objc_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem -lobjc "$out/objc_$a.o" -o "$out/objc_$a" -no_fixup_chains
done
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fobjc-arc -fno-stack-protector -c "$here/plug.m" -o "$out/plug_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -dylib -install_name @rpath/libplug.dylib -L"$here" -lSystem -lobjc "$out/plug_$a.o" -o "$out/libplug_$a.dylib" -no_fixup_chains
    clang -target $a-apple-macos11 -O1 -fno-stack-protector -c "$here/dl.c" -o "$out/dl_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem -lobjc "$out/dl_$a.o" -o "$out/dl_$a" -no_fixup_chains
done
for a in x86_64 arm64; do
    clang++ -target $a-apple-macos11 -std=c++17 -O1 -fno-stack-protector -fexceptions -nostdinc++ -c "$here/cxx.cpp" -o "$out/cxx_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem -lc++ "$out/cxx_$a.o" -o "$out/cxx_$a" -no_fixup_chains
done
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fno-stack-protector -c "$here/dns.c" -o "$out/dns_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem "$out/dns_$a.o" -o "$out/dns_$a" -no_fixup_chains
done
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fno-stack-protector -c "$here/fs.c" -o "$out/fs_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem "$out/fs_$a.o" -o "$out/fs_$a" -no_fixup_chains
done
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fno-stack-protector -c "$here/net.c" -o "$out/net_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem "$out/net_$a.o" -o "$out/net_$a" -no_fixup_chains
done
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fno-stack-protector -c "$here/thread.c" -o "$out/thread_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem "$out/thread_$a.o" -o "$out/thread_$a" -no_fixup_chains
done
clang -target x86_64-apple-macos11 -O1 -c "$here/sig.c" -o "$out/sig.o"
"$ld" -arch x86_64 -platform_version macos 11.0 11.0 -L"$here" -lSystem "$out/sig.o" -o "$out/sig_x86_64"
"$ld" -arch x86_64 -platform_version macos 13.0 13.0 -L"$here" -lSystem "$out/hello_x86_64.o" -o "$out/hello_chained" -fixup_chains
python3 - "$out" <<'PY'
import struct, sys
o = sys.argv[1]
a, b = open(o + "/hello_x86_64", "rb").read(), open(o + "/hello_arm64", "rb").read()
off1 = 0x4000; off2 = off1 + (len(a) + 0x3fff) // 0x4000 * 0x4000
d = bytearray(off2 + len(b))
d[:48] = struct.pack(">II", 0xcafebabe, 2) + struct.pack(">5I", 0x01000007, 3, off1, len(a), 14) + struct.pack(">5I", 0x0100000c, 0, off2, len(b), 14)
d[off1:off1 + len(a)] = a; d[off2:] = b
open(o + "/hello_universal", "wb").write(d)
PY
echo "$out"
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fobjc-arc -fno-stack-protector -c "$here/cf.m" -o "$out/cf_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem -lobjc -lCoreFoundation "$out/cf_$a.o" -o "$out/cf_$a" -no_fixup_chains
done
# An app bundle using Foundation: Found.app with an Info.plist and resources.
for a in x86_64 arm64; do
    app=$out/Found_$a.app/Contents; mkdir -p "$app/MacOS" "$app/Resources/en.lproj"
    clang -target $a-apple-macos11 -O1 -fobjc-arc -fno-stack-protector -c "$here/found.m" -o "$out/found_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem -lobjc -lCoreFoundation "$out/found_$a.o" -o "$app/MacOS/found" -no_fixup_chains
    cp "$here/Found-Info.plist" "$app/Info.plist"
    printf 'Hello from a resource' > "$app/Resources/greeting.txt"
    cp "$here/Found-Localizable.strings" "$app/Resources/en.lproj/Localizable.strings"
done
# The C++ standard library: compiled against LLVM's libc++ headers (libcxx/fetch.sh), linked
# against Prism's built libc++ (libcxx/build.sh). Skipped when either is missing.
lcx=$here/../../crates/loos-prism/libcxx
lcxdylib=${PRISM_LIBCXX:-$here/../../out/prism-libcxx/libc++.1.dylib}
lcxsrc=${LIBCXX_SRC:-$here/../../out/third_party/llvm-project}/libcxx
if [ -f "$lcxdylib" ] && [ -f "$lcxsrc/include/__config" ]; then
    mkdir -p "$out/libcxx-gen"
    cp "$lcx/__config_site" "$out/libcxx-gen/__config_site"
    sed 's/@_LIBCPP_ASSERTION_HANDLER_CONTENT@//' "$lcxsrc/vendor/llvm/default_assertion_handler.in" > "$out/libcxx-gen/__assertion_handler"
    for a in x86_64 arm64; do
        clang++ -target $a-apple-macos11 -std=c++20 -O1 -fno-stack-protector -nostdinc++ -nostdlibinc \
            -isystem "$out/libcxx-gen" -isystem "$lcxsrc/include" -isystem "$here/../../crates/loos-prism/sdk/include" \
            -Wno-macro-redefined -c "$here/stl.cpp" -o "$out/stl_$a.o"
        "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem "$lcxdylib" "$out/stl_$a.o" -o "$out/stl_$a" -undefined dynamic_lookup -no_fixup_chains
    done
fi
# libdispatch, NSThread, locks, NSOperationQueue (imports resolved by the loader: flat lookup).
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fobjc-arc -fblocks -fno-stack-protector -c "$here/gcd.m" -o "$out/gcd_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem -lobjc -lCoreFoundation "$out/gcd_$a.o" -o "$out/gcd_$a" -undefined dynamic_lookup -no_fixup_chains
done
# NSJSONSerialization, formatters, NSTimeZone.
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fobjc-arc -fno-stack-protector -c "$here/json.m" -o "$out/json_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem -lobjc -lCoreFoundation "$out/json_$a.o" -o "$out/json_$a" -undefined dynamic_lookup -no_fixup_chains
done
# NSURLSession against an in-process HTTP server.
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fobjc-arc -fno-stack-protector -c "$here/http.m" -o "$out/http_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem -lobjc -lCoreFoundation "$out/http_$a.o" -o "$out/http_$a" -undefined dynamic_lookup -no_fixup_chains
done
# The AppKit probe: a window, a paint and a clean quit through the win32k window bridge.
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fobjc-arc -fblocks -fno-stack-protector -c "$here/gui.m" -o "$out/gui_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem -lobjc "$out/gui_$a.o" -o "$out/gui_$a" -undefined dynamic_lookup -no_fixup_chains
done
# The CLI/ABI probe: fts, POSIX regex, libm, setjmp, wide strings and uuid.
for a in x86_64 arm64; do
    clang -target $a-apple-macos11 -O1 -fno-stack-protector -c "$here/compat.c" -o "$out/compat_$a.o"
    "$ld" -arch $a -platform_version macos 11.0 11.0 -L"$here" -lSystem "$out/compat_$a.o" -o "$out/compat_$a" -undefined dynamic_lookup -no_fixup_chains
done

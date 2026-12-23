#!/usr/bin/env bash
# Regenerate the real-compiler driver fixtures used by loos-syshost /
# loos-kmod tests:
#   crates/loos-kmod/tests/fixtures/loos_test.ko   (clang misc char driver)
#   crates/loos-kmod/tests/fixtures/pcinet.ko      (clang PCI/net/DMA/IRQ)
#   crates/loos-kmod/tests/fixtures/pcinet_msi.ko  (clang PCI/net, MSI)
#   crates/loos-kmod/tests/fixtures/parammod.ko    (clang module params)
#   crates/loos-kmod/tests/fixtures/workmod.ko     (clang work/timer/completion)
#   crates/loos-kmod/tests/fixtures/inputmod.ko    (clang input device)
#   crates/loos-kmod/tests/fixtures/platmod.ko     (clang platform driver)
#   crates/loos-syshost/tests/fixtures/wdm.sys     (MinGW WDM PnP driver)
#   crates/loos-syshost/tests/fixtures/kmdf.sys    (MinGW KMDF driver)
#   crates/loos-syshost/tests/fixtures/dxgkfull.sys (MinGW KMDDOD miniport)
#   crates/loos-syshost/tests/fixtures/dxgkmin.sys  (MinGW full WDDM miniport)
#   crates/loos-syshost/tests/fixtures/class_driver_signed.sys (boot test class driver)
#   crates/loos-kmod/tests/fixtures/loos_test_signed.ko (boot test misc driver)
# Requires clang and x86_64-w64-mingw32-gcc (with libntoskrnl), and openssl.
# Signs fixtures with an ephemeral test root (CN=LoOS Test Root CA), writes
# the public root certificate to crates/loos-security/testdata/loos-test-root.der
# and discards the private key. Never commit a production private key.
set -eu
here=$(cd "$(dirname "$0")" && pwd); root=$here/..
clang=${CLANG:-clang}
mingw=${MINGW_CC:-x86_64-w64-mingw32-gcc}
sysroot=$($mingw -print-sysroot 2>/dev/null || true)
libdir=${MINGW_LIBDIR:-$sysroot/lib}
[ -d "$libdir" ] || libdir=/usr/x86_64-w64-mingw32/sys-root/mingw/lib

$clang --target=x86_64-linux-gnu -c -ffreestanding -nostdlib -mno-red-zone \
  -mcmodel=kernel -fno-pie -O2 \
  -o "$root/crates/loos-kmod/tests/fixtures/loos_test.ko" \
     "$root/crates/loos-kmod/tests/fixtures/testmod.c"
$clang --target=x86_64-linux-gnu -c -ffreestanding -nostdlib -mno-red-zone \
  -mcmodel=kernel -fno-pie -O2 \
  -o "$root/crates/loos-kmod/tests/fixtures/pcinet.ko" \
     "$root/crates/loos-kmod/tests/fixtures/pcinet.c"
$clang --target=x86_64-linux-gnu -c -ffreestanding -nostdlib -mno-red-zone \
  -mcmodel=kernel -fno-pie -O2 \
  -o "$root/crates/loos-kmod/tests/fixtures/pcinet_msi.ko" \
     "$root/crates/loos-kmod/tests/fixtures/pcinet_msi.c"
$clang --target=x86_64-linux-gnu -c -ffreestanding -nostdlib -mno-red-zone \
  -mcmodel=kernel -fno-pie -O2 \
  -o "$root/crates/loos-kmod/tests/fixtures/parammod.ko" \
     "$root/crates/loos-kmod/tests/fixtures/parammod.c"
$clang --target=x86_64-linux-gnu -c -ffreestanding -nostdlib -mno-red-zone \
  -mcmodel=kernel -fno-pie -O2 \
  -o "$root/crates/loos-kmod/tests/fixtures/workmod.ko" \
     "$root/crates/loos-kmod/tests/fixtures/workmod.c"
$clang --target=x86_64-linux-gnu -c -ffreestanding -nostdlib -mno-red-zone \
  -mcmodel=kernel -fno-pie -O2 \
  -o "$root/crates/loos-kmod/tests/fixtures/inputmod.ko" \
     "$root/crates/loos-kmod/tests/fixtures/inputmod.c"
$clang --target=x86_64-linux-gnu -c -ffreestanding -nostdlib -mno-red-zone \
  -mcmodel=kernel -fno-pie -O2 \
  -o "$root/crates/loos-kmod/tests/fixtures/platmod.ko" \
     "$root/crates/loos-kmod/tests/fixtures/platmod.c"
$mingw -shared -nostdlib -fno-stack-protector \
  -Wl,--subsystem,native -Wl,-e,DriverEntry \
  -o "$root/crates/loos-syshost/tests/fixtures/wdm.sys" \
     "$root/crates/loos-syshost/tests/fixtures/wdm.c" \
  -L"$libdir" -lntoskrnl
$mingw -shared -nostdlib -fno-stack-protector \
  -Wl,--subsystem,native -Wl,-e,DriverEntry \
  -o "$root/crates/loos-syshost/tests/fixtures/ndis5.sys" \
     "$root/crates/loos-syshost/tests/fixtures/ndis5.c" \
  -L"$libdir" -lntoskrnl -lndis
# KMDF fixture: wdfldr.sys has no MinGW import library here, so generate
# one from a .def with dlltool (imports WdfVersionBind only).
dlltool=${DLLTOOL:-x86_64-w64-mingw32-dlltool}
wdf_tmp=$(mktemp -d)
printf 'LIBRARY wdfldr.sys\nEXPORTS\n WdfVersionBind\n WdfVersionUnbind\n' > "$wdf_tmp/wdfldr.def"
"$dlltool" -d "$wdf_tmp/wdfldr.def" -l "$wdf_tmp/libwdfldr.a"
$mingw -shared -nostdlib -fno-stack-protector \
  -Wl,--subsystem,native -Wl,-e,DriverEntry \
  -o "$root/crates/loos-syshost/tests/fixtures/kmdf.sys" \
     "$root/crates/loos-syshost/tests/fixtures/kmdf.c" \
  -L"$wdf_tmp" -lwdfldr -L"$libdir" -lntoskrnl
rm -rf "$wdf_tmp"
# DXGK fixtures: same dlltool trick for the dxgkrnl.sys import library.
dxk_tmp=$(mktemp -d)
printf 'LIBRARY dxgkrnl.sys\nEXPORTS\n DxgkInitialize\n DxgkInitializeDisplayOnlyDriver\n DxgkInitializeDisplayBasicDriver\n DxgkGetScanoutBuffer\n' > "$dxk_tmp/dxgkrnl.def"
"$dlltool" -d "$dxk_tmp/dxgkrnl.def" -l "$dxk_tmp/libdxgkrnl.a"
for dxk in dxgkfull dxgkmin; do
  $mingw -shared -nostdlib -fno-stack-protector \
    -Wl,--subsystem,native -Wl,-e,DriverEntry \
    -o "$root/crates/loos-syshost/tests/fixtures/$dxk.sys" \
       "$root/crates/loos-syshost/tests/fixtures/$dxk.c" \
    -L"$dxk_tmp" -ldxgkrnl -L"$libdir" -lntoskrnl
done
rm -rf "$dxk_tmp"
# LoOS-signed variants (ephemeral CA -> leaf test chain; CN is asserted).
mkdir -p "$root/build" "$root/crates/loos-security/testdata"
tmpkey=$(mktemp -d "$root/build/fixture-pki.XXXXXX")
trap 'rm -rf "$tmpkey"' EXIT
# Synthetic class driver for boot/modules_test.sh, built by the testdata example.
cargo run -q --offline --manifest-path "$root/crates/Cargo.toml" \
  -p loos-syshost --features testdata --example make_test_sys -- "$tmpkey/class_driver.sys" >/dev/null
cp "$tmpkey/class_driver.sys" "$root/crates/loos-syshost/tests/fixtures/class_driver.sys"
openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
  -subj "/CN=LoOS Test Root CA" -keyout "$tmpkey/ca-key.pem" -out "$tmpkey/ca.pem" >/dev/null 2>&1
openssl req -newkey rsa:2048 -nodes -subj "/CN=LoOS Test Signer" \
  -keyout "$tmpkey/key.pem" -out "$tmpkey/leaf.csr" >/dev/null 2>&1
printf 'basicConstraints=critical,CA:FALSE\nkeyUsage=digitalSignature\n' > "$tmpkey/ext.cnf"
openssl x509 -req -in "$tmpkey/leaf.csr" -CA "$tmpkey/ca.pem" -CAkey "$tmpkey/ca-key.pem" \
  -CAcreateserial -days 3650 -extfile "$tmpkey/ext.cnf" -out "$tmpkey/cert.pem" >/dev/null 2>&1
openssl x509 -in "$tmpkey/cert.pem" -outform DER -out "$tmpkey/cert.der" >/dev/null 2>&1
openssl x509 -in "$tmpkey/ca.pem" -outform DER -out "$tmpkey/ca.der" >/dev/null 2>&1
cp "$tmpkey/ca.der" "$root/crates/loos-security/testdata/loos-test-root.der"
python3 "$root/tools/sign_loos.py" \
  "$root/crates/loos-syshost/tests/fixtures/wdm.sys" "$tmpkey/key.pem" \
  "$root/crates/loos-syshost/tests/fixtures/wdm_signed.sys" "$tmpkey/cert.der" "$tmpkey/ca.der"
python3 "$root/tools/sign_loos.py" \
  "$tmpkey/class_driver.sys" "$tmpkey/key.pem" \
  "$root/crates/loos-syshost/tests/fixtures/class_driver_signed.sys" "$tmpkey/cert.der" "$tmpkey/ca.der"
python3 "$root/tools/sign_loos.py" \
  "$root/crates/loos-kmod/tests/fixtures/pcinet.ko" "$tmpkey/key.pem" \
  "$root/crates/loos-kmod/tests/fixtures/pcinet_signed.ko" "$tmpkey/cert.der" "$tmpkey/ca.der"
python3 "$root/tools/sign_loos.py" \
  "$root/crates/loos-kmod/tests/fixtures/loos_test.ko" "$tmpkey/key.pem" \
  "$root/crates/loos-kmod/tests/fixtures/loos_test_signed.ko" "$tmpkey/cert.der" "$tmpkey/ca.der"
# Untrusted/self-signed variants used by the boot refusal tests: a separate attacker
# certificate whose key signs the image, never chaining to the pinned LoOS test root.
openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
  -subj "/CN=LoOS Untrusted Test Signer" -keyout "$tmpkey/untrusted-key.pem" -out "$tmpkey/untrusted.pem" \
  -addext "basicConstraints=critical,CA:FALSE" -addext "keyUsage=critical,digitalSignature" >/dev/null 2>&1
openssl x509 -in "$tmpkey/untrusted.pem" -outform DER -out "$tmpkey/untrusted.der" >/dev/null 2>&1
python3 "$root/tools/sign_loos.py" \
  "$tmpkey/class_driver.sys" "$tmpkey/untrusted-key.pem" \
  "$root/crates/loos-syshost/tests/fixtures/class_driver_untrusted.sys" "$tmpkey/untrusted.der"
python3 "$root/tools/sign_loos.py" \
  "$root/crates/loos-kmod/tests/fixtures/loos_test.ko" "$tmpkey/untrusted-key.pem" \
  "$root/crates/loos-kmod/tests/fixtures/loos_test_untrusted.ko" "$tmpkey/untrusted.der"
# Signed driver catalog over the signed fixtures above (loos-drivers tests).
mkdir -p "$root/crates/loos-drivers/tests/fixtures"
python3 "$root/tools/build_driver_catalog.py" \
  "$root/crates/loos-drivers/tests/fixtures/catalog.txt" \
  "$root/crates/loos-kmod/tests/fixtures/pcinet_signed.ko" \
  "$root/crates/loos-syshost/tests/fixtures/wdm_signed.sys"
python3 "$root/tools/sign_loos.py" \
  "$root/crates/loos-drivers/tests/fixtures/catalog.txt" "$tmpkey/key.pem" \
  "$root/crates/loos-drivers/tests/fixtures/catalog.signed" "$tmpkey/cert.der" "$tmpkey/ca.der"
rm -rf "$tmpkey"
trap - EXIT

echo "fixtures rebuilt:"
ls -la "$root/crates/loos-kmod/tests/fixtures/"*.ko "$root/crates/loos-syshost/tests/fixtures/"*.sys

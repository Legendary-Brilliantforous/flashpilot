#!/bin/bash
# Build FlashPilotDPC.apk with the Android SDK command-line tools only
# (no Gradle): aapt2 -> javac -> d8 -> zipalign -> apksigner.
# Usage: ./build.sh   (reads ANDROID_SDK_ROOT or ~/.android-sdk)
set -e
HERE="$(cd "$(dirname "$0")" && pwd)"
SDK="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/.android-sdk}}"
# Common default SDK location (Android Studio / sdkmanager layout) as fallback.
if [ ! -d "$SDK/build-tools" ] && [ -d "$HOME/Android/Sdk/build-tools" ]; then
    SDK="$HOME/Android/Sdk"
fi
# Build-tools / platform: prefer the original pinned versions (34.0.0 /
# android-28) when installed, else the newest available. aapt2/d8 output is
# stable across recent build-tools; compiling against a newer platform jar is
# fine (the manifest still targets SDK 28).
if [ -d "$SDK/build-tools/34.0.0" ]; then
    BT="$SDK/build-tools/34.0.0"
else
    BT="$(ls -1d "$SDK/build-tools"/* 2>/dev/null | sort -V | tail -1)"
fi
if [ -d "$SDK/platforms/android-28" ]; then
    AJAR="$SDK/platforms/android-28/android.jar"
else
    AJAR="$(ls -1d "$SDK/platforms"/android-* 2>/dev/null | sort -V | tail -1)/android.jar"
fi
for f in "$BT/aapt2" "$BT/d8" "$BT/zipalign" "$BT/apksigner" "$AJAR"; do
    [ -e "$f" ] || { echo "missing: $f (install: platforms;android-28 + build-tools;34.0.0)"; exit 1; }
done
ZXING_JAR="$HERE/libs/core-3.5.3.jar"
if [ ! -f "$ZXING_JAR" ]; then
    echo "missing: $ZXING_JAR (ZXing core 3.5.3 is vendored; see libs/README.md)" >&2
    exit 1
fi
OUT="$HERE/build"
APK_OUT="${APK_OUT:-$HERE/../../mdm_qr/serve/flashpilot-dpc.apk}"
rm -rf "$OUT"; mkdir -p "$OUT/classes" "$OUT/resflat"
"$BT/aapt2" compile --dir "$HERE/res" -o "$OUT/resflat.zip"
"$BT/aapt2" link -o "$OUT/base.apk" -I "$AJAR" \
    --manifest "$HERE/AndroidManifest.xml" "$OUT/resflat.zip"
javac --release 8 -cp "$AJAR:$ZXING_JAR" -d "$OUT/classes" \
    "$HERE/src/org/flashpilot/dpc/"*.java
"$BT/d8" --lib "$AJAR" --output "$OUT" \
    $(find "$OUT/classes" -name "*.class") "$ZXING_JAR"
cp "$OUT/base.apk" "$OUT/unaligned.apk"
(cd "$OUT" && zip -q -j unaligned.apk classes.dex)
# Signing: default is the auto-created debug keystore. A release build can
# override every parameter via FP_KEYSTORE / FP_KEY_ALIAS / FP_KEYSTORE_PASS /
# FP_KEY_PASS (the release key must already exist; it is never generated here).
KS="${FP_KEYSTORE:-$HERE/debug.keystore}"
KS_ALIAS="${FP_KEY_ALIAS:-androiddebugkey}"
KS_STORE_PASS="${FP_KEYSTORE_PASS:-android}"
KS_KEY_PASS="${FP_KEY_PASS:-$KS_STORE_PASS}"
if [ ! -f "$KS" ] && [ -z "${FP_KEYSTORE:-}" ]; then
    keytool -genkeypair -keystore "$KS" -alias "$KS_ALIAS" \
        -storepass "$KS_STORE_PASS" -keypass "$KS_KEY_PASS" -keyalg RSA \
        -keysize 2048 -validity 10950 -dname "CN=Android Debug,O=Android,C=US"
fi
"$BT/zipalign" -f 4 "$OUT/unaligned.apk" "$OUT/aligned.apk"
"$BT/apksigner" sign --ks "$KS" --ks-key-alias "$KS_ALIAS" \
    --ks-pass "pass:$KS_STORE_PASS" --key-pass "pass:$KS_KEY_PASS" \
    --out "$APK_OUT" "$OUT/aligned.apk"
"$BT/apksigner" verify --print-certs "$APK_OUT" | head -3
echo "APK: $APK_OUT"
"$BT/apksigner" verify --print-certs "$APK_OUT" >/dev/null
# Extract the signing certificate from the v1 RSA block and print the
# provisioning checksum: SHA-256 of the certificate DER, base64url, no padding.
# PKCS#7 `-print_certs -outform DER` prints text, not DER — convert via PEM
# and `openssl x509 -outform DER` so the printed value matches the Rust
# `apk-cert-checksum` path and PROVISIONING_DEVICE_ADMIN_SIGNATURE_CHECKSUM.
python3 - "$APK_OUT" <<'EOF'
import sys, zipfile, hashlib, base64
from subprocess import run
z = zipfile.ZipFile(sys.argv[1])
rsa = [n for n in z.namelist() if n.startswith("META-INF/") and n.endswith((".RSA", ".DSA", ".EC"))]
der = z.read(rsa[0])
p = run(["openssl", "pkcs7", "-inform", "DER", "-in", "/dev/stdin",
         "-print_certs", "-outform", "PEM"], input=der, capture_output=True)
if p.returncode != 0 or b"BEGIN CERTIFICATE" not in p.stdout:
    raise SystemExit("could not read PKCS#7 certificate from " + rsa[0])
q = run(["openssl", "x509", "-inform", "PEM", "-outform", "DER"],
        input=p.stdout, capture_output=True)
if q.returncode != 0 or not q.stdout:
    raise SystemExit("could not convert signing certificate to DER")
h = hashlib.sha256(q.stdout).digest()
print("CERT_SHA256_HEX=" + h.hex())
print("CERT_CHECKSUM_B64URL=" + base64.urlsafe_b64encode(h).decode().rstrip("="))
EOF

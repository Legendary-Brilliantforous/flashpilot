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
OUT="$HERE/build"
APK_OUT="${APK_OUT:-$HERE/../../mdm_qr/serve/flashpilot-dpc.apk}"
# Access email baked into the app (the gate in MainActivity).
# Override per build: FP_ACCESS_EMAIL=tech@shop.example ./build.sh
ACCESS_EMAIL="${FP_ACCESS_EMAIL:-flashpilot@local}"
rm -rf "$OUT"; mkdir -p "$OUT/classes" "$OUT/resflat" "$OUT/gen/org/flashpilot/dpc"
cat > "$OUT/gen/org/flashpilot/dpc/AccessConfig.java" <<EOF
package org.flashpilot.dpc;
final class AccessConfig {
    static final String ACCESS_EMAIL = "$ACCESS_EMAIL";
}
EOF
echo "access email: $ACCESS_EMAIL"
"$BT/aapt2" compile --dir "$HERE/res" -o "$OUT/resflat.zip"
"$BT/aapt2" link -o "$OUT/base.apk" -I "$AJAR" \
    --manifest "$HERE/AndroidManifest.xml" "$OUT/resflat.zip"
javac --release 8 -cp "$AJAR" -d "$OUT/classes" \
    "$HERE/src/org/flashpilot/dpc/"*.java "$OUT/gen/org/flashpilot/dpc/AccessConfig.java"
"$BT/d8" --output "$OUT" $(find "$OUT/classes" -name "*.class")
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
CERTDER="$OUT/cert.der"
"$BT/apksigner" verify --print-certs "$APK_OUT" >/dev/null
# Extract the signing cert (v1 RSA block) and print the provisioning checksum:
# SHA-256 of the DER cert, base64url, no padding.
python3 - "$APK_OUT" <<'EOF'
import sys, zipfile, hashlib, base64
z = zipfile.ZipFile(sys.argv[1])
rsa = [n for n in z.namelist() if n.startswith("META-INF/") and n.endswith((".RSA", ".DSA", ".EC"))]
der = z.read(rsa[0])
# PKCS#7 SignedData -> first certificate (works for apksigner v1 blocks too)
from subprocess import run
p = run(["openssl", "pkcs7", "-inform", "DER", "-in", "/dev/stdin",
         "-print_certs", "-outform", "DER"], input=der, capture_output=True)
cert = p.stdout if p.returncode == 0 else der
h = hashlib.sha256(cert).digest()
print("CERT_SHA256_HEX=" + h.hex())
print("CERT_CHECKSUM_B64URL=" + base64.urlsafe_b64encode(h).decode().rstrip("="))
EOF

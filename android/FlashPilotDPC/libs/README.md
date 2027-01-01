# Vendored libraries

## ZXing core 3.5.3 (`core-3.5.3.jar`)

- **Maven coordinates:** `com.google.zxing:core:3.5.3`
- **Source URL:** https://repo1.maven.org/maven2/com/google/zxing/core/3.5.3/core-3.5.3.jar
- **Upstream project:** https://github.com/zxing/zxing
- **Version:** 3.5.3
- **File size:** 607650 bytes
- **SHA-256:** `8d8064c1636fdaef7189dd9055c7d59950a8940a12f2293956446ec3c109fd82`
- **License:** Apache License 2.0 — https://www.apache.org/licenses/LICENSE-2.0
- **License text copy:** `LICENSE-Apache-2.0.txt` (copied from `/usr/share/common-licenses/Apache-2.0`)
- **Modifications:** None. The jar is the unmodified artifact published on Maven Central.
- **Purpose:** Offline QR-code decoding in the FlashPilot DPC provisioning QR
  scanner (`QrScanActivity`). No network access is required at runtime.

The jar is compiled into the APK by `build.sh` (`javac` classpath + `d8`).

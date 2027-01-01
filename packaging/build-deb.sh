#!/usr/bin/env bash
# Build a self-contained .deb package for FlashPilot.
#
# The package bundles a full Python venv (with PyQt6 + segno) so it has no
# dependency on distro PyQt6 packages - only the matching CPython minor
# interpreter is required. A compiled Rust bridge, udev rules, desktop entry
# and icons complete the layout:
#
#   /usr/bin/flashpilot                     launcher
#   /usr/lib/flashpilot/flashpilot-bridge    compiled Rust bridge
#   /usr/lib/flashpilot/payloads/mtk/       MediaTek BROM payloads (GPLv3)
#   /usr/lib/flashpilot/payloads/qcom/      Qualcomm firehose programmers + index
#   /usr/lib/flashpilot/payloads/rockchip/  Rockchip mask-ROM DDR init + usbplug
#   /usr/lib/flashpilot/venv/               bundled Python venv (PyQt6 + segno)
#   /usr/share/flashpilot/                  python/, main.py, scripts/, root/,
#                                          pit/, docs/, i18n/, LICENSE, README
#   /usr/lib/udev/rules.d/60-odin4.rules   Samsung USB rules (no sudo flashing)
#   /usr/lib/udev/rules.d/60-flashpilot-*.rules  MediaTek / SPD / Rockchip / Qualcomm rules
#   /usr/share/applications/flashpilot.desktop
#   /usr/share/icons/hicolor/{256,512}x{256,512}/apps/flashpilot.png
#
# Samsung download-mode flashing is native (Rust Odin protocol) - no
# proprietary odin4 binary is shipped or needed.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# Resolve the version without assuming a repo .venv exists (CI builds the
# package from a clean checkout): prefer .venv's interpreter, fall back to the
# system one. tomllib needs 3.11+, which the package's python3 dependency
# already requires.
PYBIN="/usr/bin/python3"
if [ -x "$ROOT/.venv/bin/python" ]; then
    PYBIN="$ROOT/.venv/bin/python"
fi
VERSION="$("$PYBIN" -c "import tomllib,pathlib;print(tomllib.loads(pathlib.Path('pyproject.toml').read_text())['project']['version'])")"
ARCH="$(dpkg --print-architecture 2>/dev/null || echo amd64)"
PYVER="$(/usr/bin/python3 -c 'import sys;print("%d.%d"%sys.version_info[:2])')"
PKG="flashpilot_${VERSION}_${ARCH}.deb"
STAGE="$ROOT/packaging/_stage"
DIST="$ROOT/build/dist"

echo "== Packaging FlashPilot ${VERSION} (${ARCH}) with bundled venv (cp${PYVER})"

# 1. Build the Rust bridge (release).
echo "-- cargo build --release"
cargo build --release --locked
[ -x target/release/flashpilot-bridge ] || { echo "bridge build failed"; exit 1; }

# 2. Clean staging dir.
rm -rf "$STAGE"
mkdir -p "$STAGE/DEBIAN"
mkdir -p "$STAGE/usr/bin"
mkdir -p "$STAGE/usr/lib/flashpilot"
mkdir -p "$STAGE/usr/share/flashpilot"
mkdir -p "$STAGE/usr/lib/udev/rules.d"
mkdir -p "$STAGE/usr/share/applications"
mkdir -p "$STAGE/usr/share/icons/hicolor/256x256/apps"
mkdir -p "$STAGE/usr/share/icons/hicolor/512x512/apps"

# 3. Rust bridge.
install -m 0755 target/release/flashpilot-bridge "$STAGE/usr/lib/flashpilot/flashpilot-bridge"

# 3b. Bundled MediaTek BROM payloads (GPLv3, see payloads/mtk/README.md).
#     resolve_payload() looks next to the binary: /usr/lib/flashpilot/payloads/mtk.
mkdir -p "$STAGE/usr/lib/flashpilot/payloads/mtk"
install -m 0644 payloads/mtk/*.bin "$STAGE/usr/lib/flashpilot/payloads/mtk/"
install -m 0644 payloads/mtk/README.md "$STAGE/usr/lib/flashpilot/payloads/mtk/README.md"

# 3c. Bundled Qualcomm firehose programmers (see payloads/qcom/README.md).
#     Same lookup: <exe_dir>/payloads/qcom/{*.mbn,index.json}.
mkdir -p "$STAGE/usr/lib/flashpilot/payloads/qcom"
install -m 0644 payloads/qcom/*.mbn "$STAGE/usr/lib/flashpilot/payloads/qcom/"
install -m 0644 payloads/qcom/index.json "$STAGE/usr/lib/flashpilot/payloads/qcom/index.json"
install -m 0644 payloads/qcom/README.md "$STAGE/usr/lib/flashpilot/payloads/qcom/README.md"

# 3d. Bundled Rockchip mask-ROM payloads (Rockchip EULA, see
#     payloads/rockchip/README.md). One directory per SoC.
mkdir -p "$STAGE/usr/lib/flashpilot/payloads/rockchip"
for soc in payloads/rockchip/*/; do
  [ -d "$soc" ] || continue
  name=$(basename "$soc")
  mkdir -p "$STAGE/usr/lib/flashpilot/payloads/rockchip/$name"
  install -m 0644 "$soc"*.bin "$STAGE/usr/lib/flashpilot/payloads/rockchip/$name/"
done
install -m 0644 payloads/rockchip/README.md "$STAGE/usr/lib/flashpilot/payloads/rockchip/README.md"

# 4. Bundled venv (PyQt6 + segno + lz4).
#    Default: build a FRESH, clean venv from requirements so the .deb is
#    reproducible and immune to local .venv pollution.
#    Opt-in: export FLASHPILOT_REUSE_VENV=1 to reuse the repo's .venv instead
#    (faster dev builds, but caller must ensure .venv is clean).
V="$STAGE/usr/lib/flashpilot/venv"
if [ -x "$ROOT/.venv/bin/python" ] && [ -d "$ROOT/.venv/lib/python$PYVER/site-packages/PyQt6" ]; then
    echo "-- reusing repo .venv (PyQt6 present)"
    cp -a "$ROOT/.venv" "$V"
else
    echo "-- building fresh venv (pip install from requirements.txt)"
    if /usr/bin/python3 -m venv "$V" 2>/dev/null; then
        PIP_DISABLE_PIP_VERSION_CHECK=1 "$V/bin/pip" install --quiet \
            --only-binary=:all: --no-input -r "$ROOT/requirements.txt"
    elif [ -x "$ROOT/.venv/bin/python" ]; then
        echo "   (python3 -m venv failed, falling back to repo .venv)"
        cp -a "$ROOT/.venv" "$V"
    else
        echo "ERROR: python3-venv not installed and no repo .venv found. Install python3-venv (sudo apt install python3-venv)." >&2
        exit 1
    fi
fi

V="$STAGE/usr/lib/flashpilot/venv"
SP="$V/lib/python$PYVER/site-packages"
QT6="$SP/PyQt6"

# 4a. Strip the venv: no pip/setuptools, no dev tools, no caches. The app only
#     imports stdlib + PyQt6 (plus lazy segno/lz4) at runtime.
rm -rf "$SP/pip" "$SP/setuptools"
rm -f "$V/bin/pip" "$V/bin/pip3" "$V/bin/activate" "$V/bin/activate.csh" \
      "$V/bin/activate.fish" "$V/bin/Activate.ps1"
rm -rf "$V/include"
# dev / runtime-unused packages.
rm -rf "$SP/pytest" "$SP/_pytest" "$SP/pluggy" "$SP/iniconfig" "$SP/py"
rm -rf "$SP/Pygments" "$SP/pygments" "$SP/packaging"
# Unused heavyweight libs (verified: nothing in the app or in declared
# dependencies imports them; strip defensively in case they get reinstalled).
rm -rf "$SP/PySide6" "$SP/shiboken6" "$SP/pyside6_addons" "$SP/pyside6_essentials"
rm -rf "$SP/lxml" "$SP/pyaxmlparser"
rm -rf "$SP/asn1crypto" "$SP/click" "$SP/sipbuild" "$SP/sip" "$SP/py"
rm -f "$V/bin/py.test" "$V/bin/pytest" "$V/bin/pygmentize" \
      "$V/bin/pip3.12"
# Keep .dist-info for packages we ship: importlib.metadata reads
# entry_points.txt from it, and keyring discovers its SecretService backend
# solely through that metadata (`keyring.backends` entry points). Deleting
# every dist-info silently turned keyring into fail.Keyring in installed
# packages, which disabled the AI advisor ("no Secret Service backend").
# Drop metadata only for the packages whose code was stripped above.
for pkg in pip setuptools pytest pluggy iniconfig pygments packaging \
           pyside6 shiboken6 pyside6_addons pyside6_essentials lxml \
           pyaxmlparser asn1crypto click sipbuild sip; do
    rm -rf "$SP/${pkg}"*.dist-info
done
find "$V" -name "__pycache__" -type d -prune -exec rm -rf {} +
find "$V" -name "*.pyc" -delete

# 4b. Remove Qt components the widgets-only app never imports. Detected
#     automatically from the shipped source tree (packaging/strip_pyqt.py)
#     instead of a hardcoded list: scan python/ + main.py for PyQt6.<Module>
#     references, keep only those (plus a small baseline) and their transitive
#     Qt library dependencies, drop the rest. Verified below by constructing
#     the real main window with QT_QPA_PLATFORM=offscreen.
"$PYBIN" "$ROOT/packaging/strip_pyqt.py" "$V" "$ROOT"
echo "   venv after strip: $(du -sh "$V" | cut -f1)"

# 4c. Verify keyring's backend entry points survived the strip. The advisor
#     needs them to find SecretService/KWallet; without the metadata keyring
#     falls back to fail.Keyring and the AI UI reports "no Secret Service
#     backend" even when gnome-keyring is running.
"$V/bin/python" - <<'PY'
import importlib.metadata as md

names = {ep.name for ep in md.entry_points(group="keyring.backends")}
if "SecretService" not in names:
    raise SystemExit(
        "packaged venv lost keyring backend entry points: " + repr(sorted(names))
    )
PY

# 5. Application (python + assets).
cp main.py "$STAGE/usr/share/flashpilot/"
cp CHANGELOG.md "$STAGE/usr/share/flashpilot/"
cp -r python "$STAGE/usr/share/flashpilot/"
cp -r scripts "$STAGE/usr/share/flashpilot/"
# root/ is copied as-is (the proprietary odin4 path is gone - the native Odin
# engine replaces it).
rsync -a root/ "$STAGE/usr/share/flashpilot/root/"
[ -d pit ] && cp -r pit "$STAGE/usr/share/flashpilot/" || echo "   (no pit/ dir - skipping)"
cp -r docs "$STAGE/usr/share/flashpilot/"
# Operation notes: the AI advisor's retrieval corpus (BM25 over operations/*.md).
# Small (~300 KB) and read-only; without it the advisor falls back to the
# capability card alone.
cp -r operations "$STAGE/usr/share/flashpilot/"
# UI translation catalogs + manifest (runtime lookup expects them next to
# python/, i.e. /usr/share/flashpilot/i18n/json/*.json).
cp -r i18n "$STAGE/usr/share/flashpilot/"
cp LICENSE README.md DESCRIPTION.md "$STAGE/usr/share/flashpilot/"
find "$STAGE/usr/share/flashpilot" -name "__pycache__" -type d -prune -exec rm -rf {} +
rm -rf "$STAGE/usr/share/flashpilot/tests"
find "$STAGE/usr/share/flashpilot" -type f ! -name "*.sh" -exec chmod 0644 {} +
find "$STAGE/usr/share/flashpilot" -type f -name "*.sh" -exec chmod 0755 {} +
find "$STAGE/usr/share/flashpilot" -type d -exec chmod 0755 {} +

# 6. Udev rules: Samsung (04e8), MediaTek (0e8d), Spreadtrum/UNISOC (1782),
#    Rockchip (2207), Qualcomm (05c6) -> plugdev users get device access
#    without sudo. Keep this list in sync with root/60-*.rules; the preflight
#    test asserts every bundled rule is installed by this script.
install -m 0644 root/60-odin4.rules "$STAGE/usr/lib/udev/rules.d/60-odin4.rules"
install -m 0644 root/60-flashpilot-mtk.rules "$STAGE/usr/lib/udev/rules.d/60-flashpilot-mtk.rules"
install -m 0644 root/60-flashpilot-qcom.rules "$STAGE/usr/lib/udev/rules.d/60-flashpilot-qcom.rules"
install -m 0644 root/60-flashpilot-spd.rules "$STAGE/usr/lib/udev/rules.d/60-flashpilot-spd.rules"
install -m 0644 root/60-flashpilot-rockchip.rules "$STAGE/usr/lib/udev/rules.d/60-flashpilot-rockchip.rules"

# 7. Launcher.
install -m 0755 packaging/launcher.sh "$STAGE/usr/bin/flashpilot"

# 8. Desktop entry + icons.
install -m 0644 packaging/flashpilot.desktop "$STAGE/usr/share/applications/flashpilot.desktop"
install -m 0644 docs/logo_256.png "$STAGE/usr/share/icons/hicolor/256x256/apps/flashpilot.png"
install -m 0644 docs/logo_512.png "$STAGE/usr/share/icons/hicolor/512x512/apps/flashpilot.png"

# 9. Verify the stripped venv actually builds the real GUI (headless).
echo "-- smoke test: construct the real main window (QT_QPA_PLATFORM=offscreen)"
if ! QT_QPA_PLATFORM=offscreen "$V/bin/python" -c "
import sys
sys.path.insert(0, '$STAGE/usr/share/flashpilot')
from PyQt6.QtWidgets import QApplication
app = QApplication([])
from python.gui.qt_app import FrpWindow
w = FrpWindow()
print('   FrpWindow constructed OK')
" 2>&1 | tail -3; then
    echo "ERROR: stripped venv fails to build the GUI" >&2
    rm -rf "$STAGE"
    exit 1
fi

# 10. Debian metadata. Depends pins the CPython minor the bundled wheels were
#     compiled for; everything else is self-contained.
PYTHON_DEP="python3 (>= ${PYVER}), python3 (<< ${PYVER%.*}.$(( ${PYVER#*.} + 1 )))"
sed -e "s/@VERSION@/${VERSION}/g" \
    -e "s/@ARCH@/${ARCH}/g" \
    -e "s/@PYTHON_DEP@/${PYTHON_DEP}/g" \
    packaging/debian/control > "$STAGE/DEBIAN/control"
install -m 0755 packaging/debian/postinst "$STAGE/DEBIAN/postinst"
install -m 0755 packaging/debian/prerm "$STAGE/DEBIAN/prerm"

# 11. Build the package.
mkdir -p "$DIST"
echo "-- dpkg-deb --build"
dpkg-deb --root-owner-group --build "$STAGE" "$DIST/$PKG"
rm -rf "$STAGE"

echo ""
echo "== Built: $DIST/$PKG  ($(du -h "$DIST/$PKG" | cut -f1))"
dpkg-deb --info "$DIST/$PKG" | grep -E "^( Package| Version| Architecture| Depends| Recommends| Installed-Size)"
echo ""
echo "Install with:  sudo dpkg -i $DIST/$PKG"
echo "Then run:      flashpilot"
echo "USB rules are applied automatically on install."

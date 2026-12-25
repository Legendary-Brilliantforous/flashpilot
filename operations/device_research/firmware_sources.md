# Firmware sources — Firmware Hub provider register

Status: provider protocols are **researched and code-wired** as of 2026-12-22.
Scope: host-side lookup + download of **official** firmware packages from
vendor-operated sources. This is not proof that a provider result or download
has been exercised on a physical repair target.

Evidence levels used here:
- **wired/code-implemented**: Rust/Python commands and provider parsing exist;
- **researched**: protocol/source review or a provider API response is documented;
- **mock/unit-tested**: synthetic fixtures or local tests exercise parsing/safety;
- **live-hardware-verified**: only a real attached device plus the operation was
  exercised and captured; no entry here should be inferred from a network lookup.

Every provider is a clean-room reimplementation of the wire protocol; no
code is copied from the reference tools, and reference licenses are noted
for provenance only. Bundling policy is unchanged: we never ship firmware
images or vendor executables; we only talk to the vendor servers.

Samsung is documented in `samsung_flashing/` (samloader-fus, Apache-2.0,
already wired as `firmware-hub-*` bridge commands). This file covers the
remaining brands: Transsion, Oplus (OPPO/Realme/OnePlus), Xiaomi/Redmi/Poco,
Motorola, Apple.

| Brand(s) | Provider key | Primary source | Fallback |
|---|---|---|---|
| Samsung | `samsung` | samloader-fus (FUS) | — |
| Tecno / Infinix / itel | `transsion` | Google device check-in (GMS OTA) | — |
| Oppo / Realme / OnePlus | `oplus` | BBK OTA `Query_Update` + `downloadCheck` | OTA-Pulse reference |
| Xiaomi / Redmi / Poco | `xiaomi` | c.mi.com community API + MIUI fullrom endpoint | miui-updates-tracker archive |
| Motorola | `motorola` | Lenovo LMSA (`lsa.lenovo.com`) | — |
| Apple | `apple` | ipsw.me API v4 | ipsw.info (unverified) |

## 1. Transsion (Tecno / Infinix / itel) — `transsion`

Reference: `ramabondanp/transsion-ota-prober` (active, pushed 2026-12-18,
license "Other"/NOASSERTION; vendored Google checkin protobufs + identity
generators). Protocol only — clean-room rewrite in Rust.

Transsion ships its OTA packages through **Google's device check-in**
(GMS OTA). No Transsion server is contacted.

### Check-in request
- `POST https://android.googleapis.com/checkin`
- Headers: `content-type: application/x-protobuffer`,
  `content-encoding: gzip`, `accept-encoding: gzip, deflate`,
  `user-agent: Dalvik/2.1.0 (Linux; U; Android {android_version}; {model} Build/{build_tag})`
- Body: gzip-compressed protobuf `AndroidCheckinRequest`:
  - field 1 `imei` (15 random digits), 2 `id` = 0, 3 `digest` = `1-` + 40 random hex,
    4 `checkin` (AndroidCheckinProto), 6 `locale` = `en-US`, 9 `macAddr` (random hex 12),
    12 `timeZone` = `America/New_York`, 14 `version` = 3, 16 `serialNumber` (8 random hex),
    19 `macAddrType` = ["wifi"], 20 `fragment` = 0, 22 `userSerialNumber` = 0,
    29 `fetchSystemUpdates` = 1
  - `AndroidCheckinProto`: field 1 `build` (AndroidBuildProto), 8 `roaming` = `WIFI::`,
    9 `userNumber` = 0, 14 `deviceType` = 2, 18 `voiceCapable` = false
  - `AndroidBuildProto`: field 1 `id` = fingerprint, 7 `timestamp` = 0, 9 `device`

### Identity (fingerprint) construction
Per-device inputs: `oem` (TECNO/Infinix/itel), `product_base` (e.g. `KL7`,
`X6850`), region code (`OP`, `EU`, `IN`, `RU`, ... may contain hyphens like
`OP-M1`), `android_version`, and the device's current incremental
(`ro.build.version.incremental`, e.g. `260701V1096`).

```
product  = {product_base}-{region}          # region override may change base (KL7→KL7B)
device   = {oem_prefix}-{product_base}      # prefix = oem, except exact "Itel" → "itel"
fingerprint = {oem}/{product}/{device}:{android_version}/{build_tag}/{incremental}:user/release-keys
```
Canonical build tags: Android 13 → `TP1A.220624.014`, 14 → `UP1A.231005.007`,
15 → `AP3A.240905.015.A2`, 16 → `BP2A.250605.031.A3`.

### Check-in response
Protobuf `AndroidCheckinResponse`; field 5 `setting` = repeated
`GservicesSetting {1: name bytes, 2: value bytes}`. Relevant names:
`update_url`, `update_title`, `update_description`, `update_size`.
Security: accept only HTTPS URLs on exactly `android.googleapis.com` under
`/packages/ota/` or `/packages/ota-api/` (redirects may hop to `.gvt1.com`
subdomains under `/packages/`); cap fields (URL 8192, title 512, size 64,
fingerprint 1024); reject C0/C1 control characters. Absence of `update_url`
= "no update" (a successful check-in, not an error).

### Download
Plain HTTPS zip from the allowed hosts (no auth, no expiry known). The zip
carries `META-INF/com/android/metadata` (target fingerprint, incremental,
security patch, SDK) readable via absolute HTTP Range requests (Google
rejects suffix ranges); requires 206 + exact Content-Range agreement.
No checksum field is provided by check-in — verify by size + zip EOCD
structure only, and record the title/description changelog.

## 2. Oplus (OPPO / Realme / OnePlus) — `oplus`

References: `Rosmakar/realme-ota` (GPL-3.0, protocol/constants source),
`nirupha/oplus-ota` (MIT, downloader mechanics), `RemuruSama/OTA-Pulse`
(Apache-2.0, Android app). Clean-room rewrite; the AES key table below is
public protocol knowledge documented in the GPL reference.

### Lookup (get the `downloadCheck` URL)
`POST` per RealmeUI generation and region (body is a JSON envelope whose
`params` value is AES-encrypted):

| rui | region GL | CN | IN | EU |
|---|---|---|---|---|
| 1 | `https://ifota.realmemobile.com/post/Query_Update` | `https://iota.coloros.com/post/Query_Update` | `https://ifota-in.realmemobile.com/post/Query_Update` | `https://ifota-eu.realmemobile.com/post/Query_Update` |
| 2 | `https://component-ota-f.coloros.com/update/v1` | `https://component-ota.coloros.com/update/v1` | `https://component-ota-in.coloros.com/update/v1` | `https://component-ota-eu.coloros.com/update/v1` |
| 3 | `.../update/v2` (same hosts) | | | |

Inputs: `model` = `ro.product.name` (RMX…/CPH…/ONEPLUS…), `otaVersion` =
`ro.build.version.ota`, `romVersion` = first 15 chars of otaVersion,
`rui_version` = major of `ro.build.version.realmeui`, region GL/CN/IN/EU.

Body fields (JSON, all strings): `language` (`en-EN` / `zh-CN` for CN),
`romVersion`, `otaVersion`, `colorOSVersion` (7 / 11 / 12), `androidVersion`
(10.0 / 11.0 / 12.0), `model`, `productName`, `operator`, `uRegion`,
`trackRegion` (`CN`/`IN`/`GL`), `imei` (`000000000000000` for lookup),
`mode` = `0`, `registrationId`, `ota_register_trigger_id`, `deviceId`,
`version` = `2`, `type` = `1`, `otaPrefix` (= romPrefix), `isRealme`
(`1` if model starts RMX else `0`), `time` = `0`, `canCheckSelf` = `0`.
Carrier triple `nvCarrier`/`partCarrier`/`localCarrier` = `10010111` (CN)
or `00011011` (others). Headers mirror the same keys (`language`,
`romVersion`, `otaVersion`, `androidVersion`, `colorOSVersion`, `model`,
`infVersion` = `1`, `operator`, `nvCarrier`, `uRegion`, `trackRegion`,
`imei` = zeros, `mode` = `0`) plus `Accept: application/json`,
`Content-Type: application/json`, `User-Agent: NULL`.

Envelope: rui ≥ 2 → JSON `{"params": "<enc>"}`; rui 1 → raw JSON body
`{"params": "<enc>"}` as text. Response JSON: `body` (rui ≥ 2) or `resps`
(rui 1) holds the encrypted reply; `errMsg` non-null = error.

Payload encryption (15-char pseudo key `K` = `<digit 0-9><14 chars>`):
- real key = `KEYS[int(K[0])] + K[4:12]` with
  `KEYS = ["oppo1997","baed2017","java7865","231uiedn","09e32ji6","0oiu3jdy","0pej387l","2dkliuyt","20odiuye","87j3id7w"]`
- rui ≤ 1: AES-128-**ECB**, PKCS#7 pad, key from letters/digits pseudo;
  ciphertext = base64(raw) + K (ASCII, appended in clear)
- rui ≥ 2: AES-128-**CTR**, nonce/initial counter = MD5(real key) as 128-bit
  big-endian int; ciphertext = base64(raw) + K (digits pseudo)
- decrypt mirrors the same schemes (strip last 15 chars).

### Download
`downloadCheck` URL (never expires) → `HEAD` with `userId: oplus-ota|16002018`
and `User-Agent: Dalvik/2.1.0 (Linux; Android 16)` → **302** to the real CDN
object on `gauss-*.allawnfs.com`. The CDN misbehaves on HTTP/2 → force
HTTP/1.1 (ureq is HTTP/1.1). Signed CDN links live ~30–60 min; re-resolve on
resume. Verification: `x-amz-meta-filemd5` response header (MD5 of the zip)
plus Content-Length; `META-INF/com/android/metadata` (via Range reads)
carries `ota_version`, `product_name`, `version_name`, `pre-device`,
`android_version`, `security_patch` for the details card. The zip contains a
`payload.bin` (A/B OTA) — we download the package only; payload extraction is
out of scope (documented non-goal).

## 3. Xiaomi / Redmi / Poco — `xiaomi`

Reference: `XiaomiFirmwareUpdater/miui-updates-tracker` (GPL-3.0, active;
global client `official/api_client/global_website.py`). Clean-room rewrite.

### Recovery ROMs (official c.mi.com community API)
Headers: `Origin: https://new.c.mi.com`, `Referer: https://new.c.mi.com/`,
`Accept: application/json, text/plain, */*`. Envelope: `{"code":0,"msg":"success","data":...}`.
- Device list: `GET https://sgp-api.buy.mi.com/bbs/api/global/phone/getphonelist`
  → `data.phone_data.phone_list[]` (device marketing name + `id`).
- Updates: `GET https://sgp-api.buy.mi.com/bbs/api/global/phone/getdevicelist?phone_id={id}`
  → `data.device_data.device_list` map; per branch `stable_rom` / `developer_rom`:
  `version`, `rom_url` (strip `?...`), `size`. Filenames parse to codename
  (`miui_{codename}_...zip`) and region letters (`MI` global, `IN`, `EEA`, `RU`, `CN`).

### Fastboot ROMs
- Package list: `GET https://sgp-api.buy.mi.com/bbs/api/global/phone/getlinepackagelist`
  → items with `key` = `{codename}_{region}_{branch}` and `package_url`.
- Direct resolve: `HEAD https://update.intl.miui.com/updates/v1/fullromdownload.php?d={codename}&b=F&r={region}&n=`
  (Referer `https://sgp-api.buy.mi.com/miuidownload/detail?guide=2`) → 302
  `Location` (strip query) = direct `...tgz` URL; `http://www.miui.com/` in
  Location means "not available".
- No server checksums — verify by size and record filename/version. Region
  code from codename suffix mapping (`-global`→`global`, `_global` etc.;
  tracker uses `get_region_code_from_codename`).

## 4. Motorola — `motorola`

Reference: `JoshRob297/moto-firmware-downloader` (MIT, active 2026-12),
reverse-engineered from Lenovo **Software Fix / LMSA 7.6.2.10**; endpoint
inventory from `lenovo.mbg.service.*.dll` strings. Clean-room rewrite.

### Session (user account, interactive)
Requires the user's Lenovo/Motorola ID: open the login URL from
`POST /dictionary/getApiInfo.jhtml` (`dparams: {"key": "TIP_URL"}`), user
signs in, and the desktop-client handoff yields a session token
(`softwareFix://authcallback?Authorization=<JWT|32-hex>`) that the user
pastes back. Tokens are short-lived. FlashPilot stores it in the OS keyring
like AI provider keys; it is never bundled or logged.

### Wire protocol
Base `https://lsa.lenovo.com/Interface`; JSON POST with envelope
`{"client":{"version":"7.6.2.10"},"language":"en-US","windowsInfo":"Microsoft Windows 10 Pro, 64-bit","dparams":{...}}`.
Headers: `Content-Type: application/json`, `Request-Tag: lmsa`,
`Guid` + `clientUUID` (stable random UUIDs), `clientVersion`, `language:
en-US`, `windowsInfo` (base64 of the same string), `Cookie` jar,
`Authorization: <token>` (no Bearer) and `X-Device-Fingerprint`:
RSA-**PKCS1** encrypt of `"{epoch_ms}|{token}|{endpoint-last-segment}"` with
the daily public key from `POST /common/rsa.jhtml` (`data.desc`, base64
SPKI DER; refresh daily / on 410-412).

Endpoints (dparams):
- `/rescueDevice/getRomMatchParams.jhtml` → `{"modelName": "XT2435-1"}` (catalog params)
- `/rescueDevice/getNewResourceByImei.jhtml` → `{"imei": "...", "modelName": ..., "roCarrier": "retla", "sku": ...}`
- `/rescueDevice/getNewResourceBySN.jhtml` → `{"serialno": ...}` (WiFi-only tablets; unverified upstream)
- generic fallback `/rescueDevice/getNewResource.jhtml`

Responses: HTTP 200 with `{"code":"0000","desc":"Request success","content":[...]}`.
`content[]` items: `modelName`, `marketName`, `carrier`, `platform`,
`fingerPrint`, `fastboot` (bool → Fastboot vs BROM/EDL), `romResource`
`{name, uri (S3), publishDate}`, `toolResource`, `flashFlow`. Codes:
`1000` request error (unknown model/IMEI), `403` invalid/expired token,
`410/411/412` fingerprint header problems. A Spring-style 404 body
(`{"timestamp",...}`) means token accepted but path wrong.

### Download
`romResource.uri` (AWS S3, public, range-capable) + optional `toolResource.uri`.
No server checksums — verify size + zip EOCD; record fingerprint/carrier/
publish date in the details card.

## 5. Apple — `apple`

Primary: **ipsw.me API v4** (provider API/lookup wire checked 2026-12-21).
This date means provider indexing and response handling were observed over the
network; it does **not** mean Apple hardware, TSS, decryption, or restoration
was verified live.
- `GET https://api.ipsw.me/v4/device/{identifier}` (e.g. `iPhone15,2`) →
  `{"name", "identifier", "boards[]", "firmwares":[...]}`; each firmware:
  `version`, `buildid`, `sha1sum`, `md5sum`, `sha256sum`, `filesize`,
  `url` (direct `updates.cdn-apple.com` restore IPSW), `releasedate`,
  `uploaddate`, `signed` (bool).
- `GET https://api.ipsw.me/v4/devices` → all identifiers (for pickers).
- Identifier comes from the device itself: our `apple-info` (usbmuxd/lockdown)
  already returns `ProductType` — exactly the API identifier.
- Fallback: `ipsw.info` (same data, unverified — keep as documented
  alternative only until probed).
- Download: plain zip, huge (5–12 GB); verify SHA-256/SHA-1/MD5 from the API
  (strong verification, best of all providers). `.ipsw` is a zip containing
  the restore images + BuildManifest.
- **Signed IPSWs**: indexed and downloadable; `signed=true` describes Apple's
  current signing state as reported by ipsw.me, not a promise of local restore
  support. **Unsigned IPSWs**: indexed/downloadable as an archive where the
  provider exposes them, but Apple will not normally accept them for restore;
  this project does not bypass TSS/SHSH signing.
- **No Apple restore/update execution is implemented**. The download is
  code-wired and provider/unit-tested, while restoration, TSS/SHSH signing,
  recovery/DFU restore, and device acceptance remain hardware/non-goals.

## 6. Cross-provider contract (Rust bridge)

Provider JSON (check/details):
```json
{"brand":"...", "model":"...", "region":"...", "version":"...", "build":"...",
 "size_bytes":0, "filename":"...", "url":"...", "signed":null,
 "checksums":{"md5":"...","sha1":"...","sha256":"..."}, "extra":{}}
```
Download command contract: stream to `<out>.part`, fsync, atomic rename,
disk-space precheck, progress lines on stderr, size verify (+checksum when
the source provides one), cancel through the existing bridge cancel path.

## 7. Risks / open items

- Transsion: only "some devices" publish via GMS OTA (per the reference);
  models without a Google-published package answer "no update" — honest
  empty result, not an error. `Rompalace`/`calcare` (other references from
  the owner) could not be identified online; they remain unverified
  fallbacks and are not wired.
- Oplus: `getNewResourceBySN` and CN-region behavior are unverified upstream;
  rui 1 (ColorOS 7 era) devices are EOL — v2/v3 endpoints are the main path.
- Xiaomi: China-rom tracking uses a separate client (`china_website.py`) —
  global only for v1; CN devices stay a documented gap.
- Motorola: depends on a user Lenovo account token (short-lived); token
  entry must be keyring-backed; fingerprint clock-skew (412) needs a hint.
- Samsung: FUS lookup/download is wired/researched; no hardware/flash verification.
- Transsion: GMS OTA availability is model/build publication-dependent.
- Oplus: RUI-1, CN-region and serial lookup behavior retain upstream gaps.
- Xiaomi: global APIs are wired; China-rom tracking is outside v1 scope.
- Motorola: LMSA lookup requires a short-lived user Lenovo/Motorola token.
- Apple: ipsw.me is a third-party index of official Apple CDN URLs. The index's
  `signed` field is provider-reported signing metadata, not local restore proof.
- No provider is hardware-verified end-to-end yet; all lookups are read-only
  and downloads write only to the user-chosen output directory. Downloads are
  not restore/flash operations and Apple TSS/SHSH restore remains out of scope.

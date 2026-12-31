mod ai;
mod adb;
mod apk;
mod apple;
mod at;
mod bulk;
mod config;
mod device;
mod devices;
mod error;
mod fastboot;
mod flows;
mod fwtar;
mod hid;
mod hostinfo;
mod imgtools;
mod moto_flash;
mod mtk;
mod mtk_da;
mod mtk_da_patch;
mod mtk_xflash;
mod mtk_daloader;
mod mtk_exploit;
mod mtk_preloader_corpus;
mod mtk_sla;
mod rockchip;
mod rockchip_param;
mod rockchip_payload;
mod mtk_sla_keys;
mod firmware_hub;
mod mtp;
mod pac;
mod pit;
mod qualcomm;
mod sam_download;
mod sam_errors;
mod sam_setup;
mod server_flows;
mod sparse;
mod spd;
mod usb;
mod util;
use std::process::exit;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: flashpilot-bridge <command> [args...]");
        eprintln!("commands:");
        eprintln!("  detect                 list USB devices (all + Samsung filter)");
        eprintln!("  detect-merged          filter phones + merge USB/ADB into unified rows");
        eprintln!("  download-mode-device [key]  first Samsung phone genuinely in Odin/download mode (JSON, null if none)");
        eprintln!("  firmware-model <filename>   extract the Samsung model token from a firmware filename");
        eprintln!("  model-match <a> <b>         compare two device models (JSON true/false/null)");
        eprintln!("  setup-check            diagnose udev rules / permissions / ModemManager / usbmuxd setup");
        eprintln!("  detect-retry <port> [s] re-scan a previously-seen port path; reset it if wedged (busy)");
        eprintln!("  hid-list               list HID interfaces on Samsung devices");
        eprintln!(
            "  hid-open <path> <out>  send hex bytes <out> to HID report, print response hex"
        );
        eprintln!("  bulk-list              list bulk endpoints on Samsung devices");
        eprintln!("  bulk-send <t> <hex> [n] raw bulk write/read on a Samsung device");
        eprintln!("  bulk-session <t> <cmd>...  persistent session: w<hex> write, r<n> read");
        eprintln!("  mtk-detect             detect MediaTek BROM/preloader/DA devices");
        eprintln!("  mtk-da-upload <t> <da> upload Download Agent to device in BROM/preloader");
        eprintln!("  mtk-scatter <file>     parse and display scatter file info");
        eprintln!("  mtk-scatter-gpt <t> <da> <out>  generate a scatter file from the device GPT");
        eprintln!("  mtk-flash <t> <da> <scatter> <fw_dir>  flash firmware from scatter");
        eprintln!("  mtk-backup <t> <da> <scatter> <out_dir>  backup partitions");
        eprintln!("  mtk-restore-gpt <t> <da> <backup_dir> [--only a,b] [--dry-run] [--no-verify] --i-understand  restore mtk-backup-gpt images in place");
        eprintln!("  mtk-clone-part <t> <da> <src> <dst> [--dry-run] [--no-verify] --i-understand  copy one partition to another");
        eprintln!("  mtk-frp <t> <da> <scatter>  FRP bypass (wipe frp/nvdata)");
        eprintln!("  mtk-adb-enable <t> <da> <scatter> [--dry-run] [--no-verify] [--patch-vbmeta] [--no-reboot] [--backup <dir>] [--checkpoint <path>] [--out <dir>] [--prop-file <path>]  patch boot.img ramdisk for ADB");
        eprintln!(
            "  mtk-reboot <t> <da> <mode>  reboot device (0=normal,1=bl,2=rec,3=fastboot,4=brom)"
        );
        eprintln!("  mtk-emergency <t>      detect emergency/download mode devices");
        eprintln!("  mtk-bypass <t> <da> <mode> [scatter] [skip_auth]  unified bypass (standard|brom_exploit|da_auth_bypass|custom|emergency|sla_bypass)");
        eprintln!(
            "  mtk-payload-check      show which bypass_utility payloads are installed (no device)"
        );
        eprintln!(
            "  mtk-payload-list       JSON array of bundled per-SoC MTK payloads (no device)"
        );
        eprintln!(
            "  qcom-payload-check [soc] show resolved Qualcomm programmer candidates (no device)"
        );
        eprintln!("  mtk-sla-keys           BROM SLA key inventory: vendor, DA codes, provenance, fingerprints (JSON)");
        eprintln!("  mtk-brom-dump <t> <out>  run the bypass and save the BootROM if the payload offers one");
        eprintln!(
            "  mtk-bypass-sweep <t> <payload> <var1_hex> <count> [watchdog] [payload_addr] [uart]  sweep var_1 for an unknown SoC"
        );
        eprintln!("  mtk-preloader-corpus   list per-model preloader corpus dirs (no device)");
        eprintln!("  mtk-preloader-lookup <hw_code_hex>  resolve a preloader from the corpus");
        eprintln!("  rk-detect              detect Rockchip MaskROM/loader devices");
        eprintln!("  rk-info <t>            loader identity: chip, flash id, size, capabilities");
        eprintln!("  rk-load <t> <soc>      MaskROM: upload bundled DDR init + usbplug (e.g. rk3566)");
        eprintln!("  rk-upload <t> <ddr> <usbplug>  MaskROM: upload explicit stage images");
        eprintln!("  rk-payloads            list bundled Rockchip payloads (no device)");
        eprintln!("  rk-parts <t> <parameter.txt>  resolve the partition table against the device");
        eprintln!("  rk-read <t> <sector> <count> <out>  dump raw sectors");
        eprintln!("  rk-write <t> <sector> <file> \"I UNDERSTAND\"  write raw sectors");
        eprintln!("  rk-erase <t> <sector> <count> \"I UNDERSTAND\"  erase raw sectors");
        eprintln!("  rk-dump-part <t> <parameter.txt> <part> <out>  dump one named partition");
        eprintln!("  rk-erase-part <t> <parameter.txt> <part> \"I UNDERSTAND\"  erase one partition");
        eprintln!("  rk-frp <t> <parameter.txt> <backup_dir> \"I UNDERSTAND\"  clear FRP (persist + userdata)");
        eprintln!("  rk-adb-enable <t> <parameter.txt> <out_dir>  dump boot.img for ADB patching");
        eprintln!("  rk-reset <t> <normal|maskrom|poweroff|msc|disconnect>  reset the device");
        eprintln!("  mtk-emergency-mode <t> <da> [--list] [--read <part=file>] [--write <part=file>] [--erase <part>] [--backup <dir>] [--no-backup] [--no-verify] [--dry-run] [--checkpoint <path>] [--i-understand] [--reboot]  verified DA console (read-only by default)");
        eprintln!("  mtk-exploit <t> <type> [payload]  BROM exploit (mtk_bypass|kamakiri2|dump_preloader|patch_da|custom)");
        eprintln!("  mtk-gpt <t> <da>       list device GPT partition table by name (no scatter)");
        eprintln!(
            "  mtk-flash-part <t> <da> <part=file>...  write partitions by name (no scatter)"
        );
        eprintln!("  mtk-flash-samsung <t> <da> <fw_dir>  flash Samsung firmware dir (AP/BL etc, no scatter, via GPT)");
        eprintln!(
            "  mtk-read-part <t> <da> <part> <out>      read one partition by name (no scatter)"
        );
        eprintln!("  mtk-verify-part <t> <da> <part=file>...  verify-after-write: read back + SHA-256 compare");
        eprintln!("  mtk-frp-gpt <t> <da>  FRP bypass resolving lock partitions from device GPT (no scatter)");
        eprintln!(
            "  mtk-frp-brom <t> <da_dir>  FRP bypass via BROM with bundled DA containers (any MTK)"
        );
        eprintln!("  mtk-backup-gpt <t> <auto|da.bin|da_dir> <out_dir>  dump every GPT partition + manifest.json");
        eprintln!("  mtk-flash-auto <t> <folder> [--scatter P] [--da auto|da.bin|da_dir]  discover scatter and flash");
        eprintln!("  mtk-screen-lock <t> <auto|da.bin|da_dir> [--wipe-userdata]  erase lock credential stores");
        eprintln!("  qcom-detect            detect Qualcomm EDL devices");
        eprintln!("  spd-detect             detect Spreadtrum/UNISOC download devices");
        eprintln!("  spd-info <t>           full SPD device info (read-only, safe)");
        eprintln!("  spd-format <t> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr]  password wipe / factory format (no firmware flash)");
        eprintln!("  spd-frp <t> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr]  erase FRP lock partitions");
        eprintln!("  spd-backup <t> <fdl1> <fdl1_addr> <fdl2> <fdl2_addr> <out_dir>  list partitions + dump");
        eprintln!("  spd-partitions <t> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr]  list Android partition table");
        eprintln!("  spd-flash <t> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr] <part=file>...  write partitions/regions");
        eprintln!("  spd-flash-pac <t> <pac> [--mode flash|frp|backup|erase] [--out <dir>] [--fdl1-addr 0x..] [--fdl2-addr 0x..] [--no-verify]  one-PAC session");
        eprintln!("  spd-readback <t> <fdl1> <a1> <fdl2> [a2] <out.pac> [parts]  dump flash to a .pac archive");
        eprintln!("  spd-boot <t> <fdl1> <a1> [fdl2] [a2] <recovery|fastboot|normal>  reboot to target via misc BCB");
        eprintln!("  spd-spl-patch <t> <fdl1> <a1> <fdl2> [a2] <part> <out> [--hint 0xA,0xB]  SPL signcheck bypass + DHTB rehash");
        eprintln!("  spd-magic-pack <in> <out> [--load-base 0xA] --patch off=word  signature-preserving runtime patch (magic64)");
        eprintln!("  spd-reset <t>          reset device to normal mode");
        eprintln!("  qcom-sahara <t>        handshake with Qualcomm EDL device (Sahara)");
        eprintln!("  qcom-firehose <t> <programmer|auto> [--storage auto|emmc|ufs]  start Firehose session with programmer");
        eprintln!("  qcom-flash <t> <programmer|auto> <rawprogram.xml> <fw_dir> [--storage auto|emmc|ufs]  flash via Firehose rawprogram.xml");
        eprintln!("  qcom-flash-one <t> <part> <img> <sector> <count>  flash one partition (Path+Duration wiring)");
        eprintln!("  qcom-verify-part <t> <part=file>...  verify-after-write: read back + SHA-256 compare");
        eprintln!("  qcom-backup <t> <programmer|auto> <out> [--storage auto|emmc|ufs]  backup every LUN's partitions + manifest.json");
        eprintln!("  qcom-partitions <t>    get partition table via Firehose (all LUNs)");
        eprintln!("  qcom-reboot <t> <mode> reboot device (normal|edl|recovery|fastboot)");
        eprintln!("  qcom-frp-reset <t> [--programmer <path|auto>] [--wipe-data] [--storage auto|emmc|ufs]");
        eprintln!("  qcom-info <t>          get device info via Sahara");
        eprintln!("  config-show            show AppConfig / MtkConfig / SamsungConfig defaults (wires config types)");
        eprintln!("  mtk-crash-brom <bus:addr> [attempts]  crash PRELOADER (2000) into BootROM (bounded retry)\n");
        eprintln!("  mtk-brom-exploit <t> <type> [payload]  direct BROM exploit dispatch (wires mtk_brom_exploit)");
        eprintln!("  mtk-detect-extended    extended MTK detect (wires mtk_detect_extended + OperationContext)");
        eprintln!("  mtk-mem-probe <t>      probe BROM memory (wires read16/write16/write32/reset_device)");
        eprintln!("  mtk-reset <t>          reset MTK device via BROM (wires reset_device)");
        eprintln!("  adb-devices            native ADB scan as `adb devices -l` JSON lines");
        eprintln!("  flow-list              JSON registry of every flow (key, label, job, mode)");
        eprintln!("  flow-run <key> [serial] [--code C] [--partition P] [--file F]");
        eprintln!(
            "  adb-shell <s|-> <ms> <cmd...>  native `adb shell` on serial (or first device)"
        );
        eprintln!("  adb-pull <s|-> <ms> <remote> <local>  native `adb pull` via sync");
        eprintln!("  adb-push <s|-> <ms> <local> <remote>  native `adb push` via sync");
        eprintln!("  fastboot-devices       list USB devices exposing a fastboot interface (JSON)");
        eprintln!("  fastboot-cmd <t> <ms> <cmd...>  run one raw fastboot command on target (getvar/oem/erase/reboot)");
        eprintln!("  pit-parse <file>       parse Samsung PIT: header + entries JSON");
        eprintln!("  pit-model <file>       PIT header strings JSON (no magic check)");
        eprintln!("  pit-health <file>      PIT forensic verdict JSON (always exit 0)");
        eprintln!("  pit-find <file> <name> find one PIT entry by name (JSON or null)");
        eprintln!("  pit-overlaps <file>    overlap pairs (all + significant) JSON");
        eprintln!("  pac-parse <file>       parse SPD PAC container (JSON)");
        eprintln!("  pac-extract <file> <dir>  extract PAC payloads (JSON file list)");
        eprintln!("  pac-pack <dir> <out> [product]  pack folder into PAC");
        eprintln!("  boot-info <img>        Android boot image header + prop list (JSON)");
        eprintln!("  boot-patch-adb <in> <out> [--prop-file P]  patch boot ramdisk props for ADB (JSON summary)");
        eprintln!("  vbmeta-patch <in> <out> [flags]  set AVB flags (JSON, false when not AVB)");
        eprintln!("  usb-config <t> <idx>   set USB configuration <idx> on target");
        eprintln!("  usb-detach-kernel <t>  detach kernel drivers (cdc_acm) from all interfaces");
        // Linux-only discovery/watch/serial commands (sysfs + termios).
        #[cfg(target_os = "linux")]
        eprintln!("  usb-watch [--seconds N]  stream USB/tty hotplug events as JSON lines (default 30s)");
        #[cfg(target_os = "linux")]
        eprintln!("  serial-list            list USB serial ports from sysfs with driver + mode (JSON)");
        #[cfg(target_os = "linux")]
        eprintln!("  serial-session <port> [baud]  long-lived serial session (JSON lines on stdin: read|write|close)");
        #[cfg(target_os = "linux")]
        eprintln!("  serial-poke <port> [baud] [cmd] [ms]  one-shot serial probe: send cmd, print reply");
        eprintln!("  at-send <t> <cmd> [ms]  send AT command over CDC ACM, read reply");
        eprintln!(
            "  at-auto-detect        auto-detect Samsung CDC ACM diag port (no target needed)"
        );
        eprintln!("  at-kg-unlock <t> [ms] KG lock bypass via AT+KSTRINGB/KGLOCK sequence");
        eprintln!("  at-fuzz <t> <p1,p2> [ms] fuzz AT prefixes (e.g. KSTRINGB,KGLOCK,DEVCONINFO)");
        eprintln!("  at-mdm-disable <t> [ms] MDM disable via AT+MDMCONFIG");
        eprintln!("  at-carrier-unlock <t> [ms] carrier unlock via AT+CARRIERLOCK");
        eprintln!("  unified-flash <t> <image>  auto-detect chip VID and dispatch flash");
        eprintln!("  firmware-hub-check <brand> [args...]      check official firmware, one JSON object");
        eprintln!(
            "     brands: samsung --model M --region R | transsion --oem TECNO|Infinix|itel --product-base KL7 --model 'TECNO SPARK 30 Pro' --android 14 --region OP --incremental V1096 [--build-tag]"
        );
        eprintln!(
            "     oplus --model RMX... --ota-version V --rui 1|2|3 --region gl|cn|in|eu [--url <downloadCheck>] | xiaomi --codename sweet --region global --kind recovery|fastboot [--branch stable] [--phone-id/--phone-name]"
        );
        eprintln!(
            "     motorola --model XT2435-1 --imei <14-15d>|--serial S [--carrier retla] [--token <jwt|32hex>] | apple --identifier iPhone15,2 [--version 27.3|--build 24C69] [--signed-only]"
        );
        eprintln!("  firmware-hub-details <brand> [args...]    richer firmware details JSON (same args)");
        eprintln!("  firmware-hub-download <brand> <out> [args...]  download to <out> via <out>.part staging");
        eprintln!(
            "     samsung args: --model --region [--version] | legacy positional form firmware-hub-download <model> <region> <version> <out_path> still works"
        );
        eprintln!("  firmware-hub-history <model> <region>     Samsung FUS version history (JSON, legacy)");
        eprintln!("  firmware-hub-info <model> <region> <version>  Samsung FUS binary info (JSON, legacy)");
        eprintln!(
            "  ai-transcribe --file <wav> [--base-url ...] [--model ...] [--language ...] [--key ...]  transcribe audio via Whisper-compatible endpoint"
        );
        eprintln!(
            "  ai-fingerprint <t>        AI heuristic VID/PID/interface fingerprint for clones"
        );
        eprintln!("  mtp-info <t> [ms]      MTP GetDeviceInfo: ops/events/properties supported");
        eprintln!("  mtp-browser <t> [ms]   Samsung MTP browser launch (vendor op / SendObject, no ADB)");
        eprintln!("  odin-connect <t>       open Odin session to Samsung device");
        eprintln!("  odin-agent <t>         long-lived Odin session (JSON lines on stdin)");
        eprintln!("  odin-pit <t> [out]     read PIT from Samsung device");
        eprintln!("  odin-pit-mtk <t> [out] read PIT from Samsung MTK device");
        eprintln!("  odin-info <t> <pit>    show partition info from PIT");
        eprintln!("  odin-model <t>         get device model string");
        eprintln!("  odin-flash <t> <pit> <partition> <image>  flash single partition");
        eprintln!("  odin-send-pit <t> <pit> --i-understand [--dry-run] [--no-backup] [--backup <dir>]  repartition (backup first)");
        eprintln!("  odin-erase-userdata <t> --i-understand [--dry-run]  hardware-erase userdata (0x64/0x07)");
        eprintln!("  odin-t-flash <t> [--dry-run]  enable T-Flash redirection (0x64/0x08)");
        eprintln!("  odin-set-sales-code <t> <code> --i-understand [--dry-run]  set 3-char CSC/sales code (0x64/0x09)");
        eprintln!("  odin-reboot-download <t> [--dry-run]  reboot to download mode (0x67/0x02)");
        eprintln!(
            "  odin-flash-multi <t> <pit> <reboot> <part=file>...  flash multiple partitions"
        );
        exit(2);
    }

    let result = match args[1].as_str() {
        // All VIDs (not Samsung-only): a TECNO/Moto/Qualcomm ADB phone
        // must appear in plain `detect` too - the Samsung filter is
        // `detect`'s caller's choice (bridge.find_samsung filters in Python).
        "detect" => usb::detect(None),
        "detect-all" => usb::detect(None),
        "claim-test" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge claim-test <bus:address>");
                exit(2);
            }
            usb::claim_test(&args[2])
        }
        "hid-list" => hid::list_samsung_hid(),
        "hid-open" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge hid-open <path> <hex>");
                exit(2);
            }
            hid::open_and_send(&args[2], &args[3])
        }
        "bulk-list" => bulk::list_bulk_targets(),
        "bulk-send" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge bulk-send <vid:pid@bus:addr> <hex> [read_len]");
                exit(2);
            }
            let read_len = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(64);
            bulk::bulk_send(&args[2], &args[3], read_len)
        }
        "bulk-session" => {
            if args.len() < 4 {
                eprintln!(
                    "usage: flashpilot-bridge bulk-session <vid:pid@bus:addr> <w<hex>|r<n>...>"
                );
                exit(2);
            }
            bulk::bulk_session(&args[2], &args[3..])
        }
        "firmware-hub-history" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge firmware-hub-history <model> <region>");
                exit(2);
            }
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(firmware_hub::history(&args[2], &args[3]))
        }
        "firmware-hub-info" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge firmware-hub-info <model> <region> <version>");
                exit(2);
            }
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(firmware_hub::info(&args[2], &args[3], &args[4]))
        }
        "firmware-hub-check" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge firmware-hub-check <brand> [args...]");
                eprintln!("brands: samsung | transsion | oplus | xiaomi | motorola | apple (see usage above)");
                exit(2);
            }
            firmware_hub::hub_check(&args[2], &args[3..])
        }
        "firmware-hub-details" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge firmware-hub-details <brand> [args...]");
                eprintln!("brands: samsung | transsion | oplus | xiaomi | motorola | apple (see usage above)");
                exit(2);
            }
            firmware_hub::hub_details(&args[2], &args[3..])
        }
        "firmware-hub-download" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge firmware-hub-download <brand> <out_path> [args...]");
                eprintln!("   or: flashpilot-bridge firmware-hub-download <model> <region> <version> <out_path>  (Samsung legacy)");
                exit(2);
            }
            if firmware_hub::is_hub_brand(&args[2]) {
                firmware_hub::hub_download(&args[2], &args[3], &args[4..])
            } else {
                // Legacy Samsung positional form: <model> <region> <version> <out>.
                if args.len() < 6 {
                    eprintln!("usage: flashpilot-bridge firmware-hub-download <model> <region> <version> <out_path>");
                    exit(2);
                }
                let rt = tokio::runtime::Runtime::new().unwrap();
                rt.block_on(firmware_hub::download(&args[2], &args[3], &args[4], &args[5]))
            }
        }
        "mtk-detect" => mtk::detect_mtk(),
        "mtk-payload-check" => Ok(mtk_exploit::payload_check()),
        "mtk-payload-list" => Ok(mtk_exploit::payload_list_json()),
        "mtk-sla-keys" => Ok(mtk_sla_keys::inventory_json()),
        "mtk-brom-dump" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge mtk-brom-dump <target> <out_file>");
                exit(2);
            }
            mtk_exploit::brom_bypass_opts(&args[2], Some(&args[3]), true)
        }
        "mtk-da-upload" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge mtk-da-upload <target> <da_file>");
                exit(2);
            }
            mtk_da::mtk_da_upload(&args[2], &args[3])
        }
        "mtk-scatter" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge mtk-scatter <scatter_file>");
                exit(2);
            }
            mtk_da::mtk_scatter_parse(&args[2])
        }
        "mtk-flash" => {
            if args.len() < 6 {
                eprintln!("usage: flashpilot-bridge mtk-flash <target> <da_file> <scatter_file> <firmware_dir>");
                exit(2);
            }
            mtk_da::mtk_flash_firmware(&args[2], &args[3], &args[4], &args[5])
        }
        "mtk-backup" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge mtk-backup <target> <da_file> <scatter_file> <out_dir>");
                exit(2);
            }
            mtk_da::mtk_backup(&args[2], &args[3], &args[4], &args[5])
        }
        "mtk-gpt" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge mtk-gpt <target> <da_file>");
                exit(2);
            }
            mtk_da::mtk_gpt_cli(&args[2], &args[3])
        }
        "mtk-scatter-gpt" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge mtk-scatter-gpt <target> <da_file> <out_file>");
                exit(2);
            }
            mtk_da::mtk_scatter_gpt_cli(&args[2], &args[3], &args[4])
        }
        "mtk-flash-part" => {
            // mtk-flash-part <target> <da_file> <partition=file>...
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge mtk-flash-part <target> <da_file> <partition=file>...");
                exit(2);
            }
            let target = args[2].clone();
            let da = args[3].clone();
            let mut entries = Vec::new();
            for e in &args[4..] {
                if let Some((part, file)) = e.split_once('=') {
                    entries.push((part.to_string(), file.to_string()));
                } else {
                    eprintln!("usage: entry must be partition=file, got '{e}'");
                    exit(2);
                }
            }
            // Verify-after-write is ON by default; --no-verify restores the
            // legacy write+reboot behavior (no read-back compare).
            let verify = !args.iter().skip(4).any(|a| a == "--no-verify");
            mtk_da::mtk_flash_part_cli_v(&target, &da, &entries, verify)
        }
        "mtk-flash-samsung" => {
            if args.len() < 5 {
                eprintln!(
                    "usage: flashpilot-bridge mtk-flash-samsung <target> <da_file> <firmware_dir> [--no-verify]"
                );
                eprintln!(
                    "  Flashes a Samsung-tar firmware directory (*.img/*.bin) over MTK with"
                );
                eprintln!(
                    "  verify-after-write: every partition is read back and sha-compared."
                );
                exit(2);
            }
            let no_verify = args.iter().any(|a| a == "--no-verify");
            mtk_da::mtk_flash_samsung_opts(&args[2], &args[3], &args[4], no_verify)
        }
        "mtk-frp-brom" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge mtk-frp-brom <target> <da_dir> --i-understand");
                eprintln!("  FRP bypass for ANY MediaTek device via BROM with the bundled");
                eprintln!("  mtkclient DA containers (V5/V6) - no user-supplied DA needed.");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let confirmed = parse_ack_flags(&args[4..])?;
                mtk_da::mtk_frp_brom_auto(&args[2], &args[3], confirmed)
            })()
        }
        "mtk-backup-gpt" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge mtk-backup-gpt <target> <auto|da.bin|da_dir> <out_dir>");
                eprintln!("  Dumps every device GPT partition plus <out_dir>/manifest.json");
                eprintln!("  (name/offset/size/sha256).");
                exit(2);
            }
            mtk_da::mtk_backup_gpt(&args[2], &args[3], &args[4])
        }
        "mtk-restore-gpt" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge mtk-restore-gpt <target> <auto|da.bin|da_dir> <backup_dir> [--only a,b] [--dry-run] [--no-verify] --i-understand");
                eprintln!("  Writes mtk-backup-gpt images back to the same partitions, in place:");
                eprintln!("  every image is sha-verified against the manifest first, and the live");
                eprintln!("  GPT geometry must still match (offset+size) or the entry is refused.");
                eprintln!("  --dry-run inspects only. The write is read back and verified unless");
                eprintln!("  --no-verify.");
                exit(2);
            }
            let only = args
                .iter()
                .position(|a| a == "--only")
                .and_then(|i| args.get(i + 1).map(|s| s.as_str()));
            let dry_run = args.iter().any(|a| a == "--dry-run");
            let no_verify = args.iter().any(|a| a == "--no-verify");
            let i_understand = args.iter().any(|a| a == "--i-understand");
            mtk_da::mtk_restore_gpt(
                &args[2],
                &args[3],
                &args[4],
                only,
                dry_run,
                i_understand,
                no_verify,
            )
        }
        "mtk-clone-part" => {
            if args.len() < 6 {
                eprintln!("usage: flashpilot-bridge mtk-clone-part <target> <auto|da.bin|da_dir> <src_part> <dst_part> [--dry-run] [--no-verify] --i-understand");
                eprintln!("  Copies one partition's content to another on the same device.");
                eprintln!("  Destructive to <dst_part>: refuses truncation and same-partition");
                eprintln!("  clones, stages the source, verifies the destination read-back.");
                exit(2);
            }
            let dry_run = args.iter().any(|a| a == "--dry-run");
            let no_verify = args.iter().any(|a| a == "--no-verify");
            let i_understand = args.iter().any(|a| a == "--i-understand");
            mtk_da::mtk_clone_part(
                &args[2],
                &args[3],
                &args[4],
                &args[5],
                dry_run,
                i_understand,
                no_verify,
            )
        }
        "mtk-raw-read" => {
            if args.len() < 7 {
                eprintln!("usage: flashpilot-bridge mtk-raw-read <target> <auto|da.bin|da_dir> <offset> <length> <out>");
                eprintln!("  Reads an arbitrary absolute flash range (offset/length accept 0x hex,");
                eprintln!("  decimal or 64MB-style sizes). The range is split across the GPT");
                eprintln!("  partitions that cover it; unknown/gap regions are refused.");
                exit(2);
            }
            let offset = match mtk_da::parse_offset_arg(&args[4]) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: {e}");
                    exit(2);
                }
            };
            let length = match mtk_da::parse_offset_arg(&args[5]) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: {e}");
                    exit(2);
                }
            };
            mtk_da::mtk_raw_read(&args[2], &args[3], offset, length, &args[6])
        }
        "mtk-raw-write" => {
            if args.len() < 7 {
                eprintln!("usage: flashpilot-bridge mtk-raw-write <target> <auto|da.bin|da_dir> <offset> <file> --i-understand");
                eprintln!("  EXPERIMENTAL/DESTRUCTIVE: writes a file at an absolute flash offset.");
                eprintln!("  Run mtk-raw-read on the same range first to keep a backup.");
                exit(2);
            }
            if !args.iter().any(|a| a == "--i-understand") {
                eprintln!("refusing to raw-write without --i-understand");
                eprintln!("  This writes raw flash bytes at an absolute offset and can brick the");
                eprintln!("  device. Read the same range with mtk-raw-read first.");
                exit(2);
            }
            let offset = match mtk_da::parse_offset_arg(&args[4]) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: {e}");
                    exit(2);
                }
            };
            mtk_da::mtk_raw_write(&args[2], &args[3], offset, &args[5])
        }
        "mtk-da2-upload" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge mtk-da2-upload <target> <da1> <da2>");
                eprintln!("  EXPERIMENTAL: uploads a second-stage DA over a live first-stage DA.");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                mtk_da::mtk_da2_upload(&args[2], &args[3], &args[4])
            })()
        }
        "mtk-flash-auto" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge mtk-flash-auto <target> <folder> [--scatter <path>] [--da <auto|da.bin|da_dir>] [--include-boot-regions] [--format-all] [--erase-userdata] [--dry-run] [--no-verify] [--backup-before-flash <dir>] [--resume] [--checkpoint <path>]");
                eprintln!("  Discovers the scatter in <folder> (a *.txt with 'partition_index'");
                eprintln!("  and 'partition_name') unless --scatter is given; DA defaults to the");
                eprintln!("  bundled containers. Boot-area entries are skipped unless");
                eprintln!("  --include-boot-regions (then written to the DA's boot1/boot2 only).");
                eprintln!("  --format-all erases each target before download (SPFT 'Format All +");
                eprintln!("  Download'); --erase-userdata adds userdata/cache. Sparse/LZ4 images");
                eprintln!("  are normalized; A/B names fall back to <name>_a/<name>_b.");
                eprintln!("  --dry-run resolves, normalizes and validates every image (including");
                eprintln!("  the partition-fit check) but writes nothing to flash.");
                eprintln!("  --backup-before-flash <dir> dumps the exact region of every target");
                eprintln!("  partition before overwriting it (<partition>.preflash.img).");
                exit(2);
            }
            let mut scatter: Option<String> = None;
            let mut da: Option<String> = None;
            let mut flash_opts = mtk_da::FlashOptions::default();
            let mut i = 4;
            while i < args.len() {
                match args[i].as_str() {
                    "--scatter" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --scatter needs a path");
                            exit(2);
                        }
                        scatter = Some(args[i].clone());
                    }
                    "--da" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --da needs a spec (auto|da.bin|da_dir)");
                            exit(2);
                        }
                        da = Some(args[i].clone());
                    }
                    "--include-boot-regions" => flash_opts.include_boot_regions = true,
                    "--format-all" => flash_opts.format_all = true,
                    "--dry-run" => flash_opts.dry_run = true,
                    "--no-verify" => flash_opts.no_verify = true,
                    "--resume" => flash_opts.resume = true,
                    "--checkpoint" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --checkpoint needs a path");
                            exit(2);
                        }
                        flash_opts.checkpoint_path = Some(args[i].clone());
                    }
                    "--backup-before-flash" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --backup-before-flash needs a directory");
                            exit(2);
                        }
                        flash_opts.backup_dir = Some(args[i].clone());
                    }
                    "--erase-userdata" => {
                        flash_opts.erase_userdata = true;
                        flash_opts.format_all = true; // only meaningful together
                    }
                    other => {
                        eprintln!(
                            "error: unknown option '{other}' (expected --scatter <path>, \
                             --da <spec>, --include-boot-regions, --format-all, --erase-userdata, \
                             --dry-run, --no-verify, --backup-before-flash <dir>, --resume, --checkpoint <path>)"
                        );
                        exit(2);
                    }
                }
                i += 1;
            }
            mtk_da::mtk_flash_auto(
                &args[2],
                &args[3],
                scatter.as_deref(),
                da.as_deref(),
                &flash_opts,
            )
        }
        "mtk-screen-lock" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge mtk-screen-lock <target> <auto|da.bin|da_dir> [--wipe-userdata]");
                eprintln!(
                    "  Erases metadata/persistent/keystore/oemkeystore/protect1/protect2/misc"
                );
                eprintln!("  (never frp). --wipe-userdata also erases userdata/cache/nvdata:");
                eprintln!("  that is factory-reset grade and destroys all user data.");
                exit(2);
            }
            let mut wipe = false;
            for arg in &args[4..] {
                match arg.as_str() {
                    "--wipe-userdata" => wipe = true,
                    other => {
                        eprintln!("error: unknown option '{other}' (expected --wipe-userdata)");
                        exit(2);
                    }
                }
            }
            mtk_da::mtk_screen_lock(&args[2], &args[3], wipe)
        }
        "mtk-read-part" => {
            if args.len() < 6 {
                eprintln!("usage: flashpilot-bridge mtk-read-part <target> <da_file> <partition> <out_file>");
                exit(2);
            }
            mtk_da::mtk_read_part_cli(&args[2], &args[3], &args[4], &args[5])
        }
        "mtk-verify-part" => {
            // mtk-verify-part <target> <da_file> <partition=file>...
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge mtk-verify-part <target> <da_file> <partition=file>...");
                exit(2);
            }
            let target = args[2].clone();
            let da = args[3].clone();
            let mut entries = Vec::new();
            for e in &args[4..] {
                if let Some((part, file)) = e.split_once('=') {
                    entries.push((part.to_string(), file.to_string()));
                } else {
                    eprintln!("usage: entry must be partition=file, got '{e}'");
                    exit(2);
                }
            }
            mtk_da::mtk_verify_part_cli(&target, &da, &entries)
        }
        "mtk-frp" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge mtk-frp <target> <da_file> <scatter_file> --i-understand");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let confirmed = parse_ack_flags(&args[5..])?;
                mtk_da::mtk_frp_bypass(&args[2], &args[3], &args[4], confirmed)
            })()
        }
        "mtk-frp-gpt" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge mtk-frp-gpt <target> <da_file> --i-understand");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let confirmed = parse_ack_flags(&args[4..])?;
                mtk_da::mtk_frp_bypass_gpt(&args[2], &args[3], confirmed)
            })()
        }
        "mtk-adb-enable" => {
            if args.len() < 5 {
                eprintln!(
                    "usage: flashpilot-bridge mtk-adb-enable <target> <da_file> <scatter_file> \
                     [--dry-run] [--no-verify] [--backup <dir>] [--checkpoint <path>] \
                     [--out <dir>] [--prop-file <path>] [--patch-vbmeta] [--no-reboot]"
                );
                exit(2);
            }
            let mut adb_opts = mtk_da::AdbEnableOptions::default();
            let mut i = 5;
            while i < args.len() {
                match args[i].as_str() {
                    "--dry-run" => adb_opts.dry_run = true,
                    "--no-verify" => adb_opts.no_verify = true,
                    "--patch-vbmeta" => adb_opts.patch_vbmeta = true,
                    "--no-reboot" => adb_opts.reboot = false,
                    "--backup" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --backup needs a directory");
                            exit(2);
                        }
                        adb_opts.backup_dir = Some(args[i].clone());
                    }
                    "--checkpoint" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --checkpoint needs a path");
                            exit(2);
                        }
                        adb_opts.checkpoint_path = Some(args[i].clone());
                    }
                    "--out" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --out needs a directory");
                            exit(2);
                        }
                        adb_opts.out_dir = args[i].clone();
                    }
                    "--prop-file" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --prop-file needs a path");
                            exit(2);
                        }
                        adb_opts.prop_file = Some(args[i].clone());
                    }
                    other => {
                        eprintln!(
                            "error: unknown option '{other}' (expected --dry-run, --no-verify, \
                             --backup <dir>, --checkpoint <path>, --out <dir>, --prop-file <path>, \
                             --patch-vbmeta, --no-reboot)"
                        );
                        exit(2);
                    }
                }
                i += 1;
            }
            mtk_da::mtk_adb_enable_opts(&args[2], &args[3], &args[4], &adb_opts)
        }
        "mtk-reboot" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge mtk-reboot <target> <da_file> <mode>");
                exit(2);
            }
            let mode: u8 = args[4].parse().unwrap_or(0);
            mtk_da::mtk_reboot(&args[2], &args[3], mode)
        }
        "mtk-emergency" => mtk_da::mtk_detect_emergency_mode(),
        "mtk-bypass" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge mtk-bypass <target> <da_file> <mode> [scatter_file] [skip_auth]");
                eprintln!("  modes: standard, brom_exploit, da_auth_bypass, custom, emergency, sla_bypass");
                exit(2);
            }
            let scatter = args.get(5).map(|s| s.as_str());
            let skip_auth = args.get(6).map(|s| s == "1").unwrap_or(false);
            mtk_da::mtk_bypass_cli(&args[2], &args[3], &args[4], scatter, skip_auth)
        }
        "mtk-emergency-mode" => {
            if args.len() < 4 {
                eprintln!(
                    "usage: flashpilot-bridge mtk-emergency-mode <target> <da_file> \
                     [--list] [--read <part=file>] [--write <part=file>] [--erase <part>] \
                     [--backup <dir>] [--no-backup] [--no-verify] [--dry-run] \
                     [--checkpoint <path>] [--i-understand] [--reboot]"
                );
                exit(2);
            }
            let mut em_opts = mtk_da::EmergencyOptions::default();
            let mut i = 4;
            while i < args.len() {
                match args[i].as_str() {
                    "--list" => em_opts.list = true,
                    "--no-backup" => em_opts.no_backup = true,
                    "--no-verify" => em_opts.no_verify = true,
                    "--dry-run" => em_opts.dry_run = true,
                    "--i-understand" => em_opts.i_understand = true,
                    "--reboot" => em_opts.reboot = true,
                    "--read" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --read needs <part=file>");
                            exit(2);
                        }
                        match mtk_da::parse_part_op(&args[i], "--read") {
                            Ok(v) => em_opts.read = Some(v),
                            Err(e) => {
                                eprintln!("error: {e}");
                                exit(2);
                            }
                        }
                    }
                    "--write" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --write needs <part=file>");
                            exit(2);
                        }
                        match mtk_da::parse_part_op(&args[i], "--write") {
                            Ok(v) => em_opts.write = Some(v),
                            Err(e) => {
                                eprintln!("error: {e}");
                                exit(2);
                            }
                        }
                    }
                    "--erase" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --erase needs <partition>");
                            exit(2);
                        }
                        em_opts.erase = Some(args[i].clone());
                    }
                    "--backup" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --backup needs a directory");
                            exit(2);
                        }
                        em_opts.backup_dir = Some(args[i].clone());
                    }
                    "--checkpoint" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --checkpoint needs a path");
                            exit(2);
                        }
                        em_opts.checkpoint_path = Some(args[i].clone());
                    }
                    other => {
                        eprintln!(
                            "error: unknown option '{other}' (expected --list, --read <part=file>, \
                             --write <part=file>, --erase <part>, --backup <dir>, --no-backup, \
                             --no-verify, --dry-run, --checkpoint <path>, --i-understand, --reboot)"
                        );
                        exit(2);
                    }
                }
                i += 1;
            }
            mtk_da::mtk_emergency_mode_opts(&args[2], &args[3], &em_opts)
        }
        "mtk-exploit" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge mtk-exploit <target> <type> [arg]");
                eprintln!("  types:");
                eprintln!(
                    "    mtk_bypass     handshake + kamakiri2 + dump+patch preloader (recommended)"
                );
                eprintln!("    kamakiri2      run the CVE-2020-11152 linecoding exploit only");
                eprintln!(
                    "    dump_preloader handshake + dump preloader from RAM (optional output"
                );
                eprintln!("                   file, default preloader.bin)");
                eprintln!("    patch_da       patch a DA/preloader file in place (payload_file)");
                eprintln!("                   optional 3rd arg: da1 (default) | da2 | parse");
                eprintln!(
                    "    custom         upload a custom payload via kamakiri2 (payload_file)"
                );
                exit(2);
            }
            let payload = args.get(4).map(|s| s.as_str());
            let payload2 = args.get(5).map(|s| s.as_str());
            match args[3].as_str() {
                "patch_da" => {
                    let err = |e: String| Err(crate::error::BridgeError::InvalidArgument(e));
                    match payload {
                        Some(path) => match std::fs::read(path) {
                            Ok(data) => {
                                let mut v = data;
                                let mode = payload2.unwrap_or("da1");
                                if mode == "parse" {
                                    let (addr, _) = mtk_exploit::parse_preloader(&v);
                                    println!(
                                        "{}: preloader header -> DA addr 0x{:x}, {} bytes",
                                        path,
                                        addr,
                                        v.len()
                                    );
                                    Ok("{}".to_string())
                                } else {
                                    let n = match mode {
                                        "da2" => mtk_exploit::patch_preloader_security_da2(&mut v),
                                        _ => mtk_exploit::patch_preloader_security_da1(&mut v),
                                    };
                                    let patched = format!("{path}.patched");
                                    match std::fs::write(&patched, &v) {
                                        Ok(()) => {
                                            println!(
                                                "{}: applied {n} patch(es) ({mode}) -> {} ({} bytes)",
                                                path,
                                                patched,
                                                v.len()
                                            );
                                            Ok("{}".to_string())
                                        }
                                        Err(e) => err(format!("write {patched}: {e}")),
                                    }
                                }
                            }
                            Err(e) => err(format!("read {path}: {e}")),
                        },
                        None => err("patch_da requires a payload_file".to_string()),
                    }
                }
                "kamakiri2" | "custom" => match payload {
                    Some(p) => mtk_exploit::brom_run_payload(&args[2], p),
                    None => Err(crate::error::BridgeError::InvalidArgument(
                        "kamakiri2/custom requires a payload_file".to_string(),
                    )),
                },
                "dump_preloader" => {
                    let res = mtk_exploit::brom_dump_preloader(
                        &args[2],
                        payload, // optional output file
                    );
                    if let Ok(report) = &res {
                        println!("{report}");
                    }
                    res
                }
                "mtk_bypass" => mtk_exploit::brom_bypass(&args[2]),
                _ => Err(mtk_exploit::unknown_type_error(&args[3])),
            }
        }
        "qcom-payload-check" => {
            let soc = args.get(2).map(|s| s.as_str()).filter(|s| !s.is_empty());
            qualcomm::payload_check(soc)
        }
        "qcom-detect" => {
            let _ = qualcomm::qcom_detect_typed();
            qualcomm::qcom_detect()
        }
        "qcom-sahara" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge qcom-sahara <target>");
                exit(2);
            }
            qualcomm::qcom_sahara_handshake(&args[2])
        }
        "qcom-firehose" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge qcom-firehose <target> <programmer|auto> [--storage auto|emmc|ufs]");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let opts = parse_qcom_options(&args[4..])?;
                if !opts.entries.is_empty() {
                    return Err(crate::error::BridgeError::InvalidArgument(format!(
                        "unexpected argument '{}'",
                        opts.entries[0]
                    )));
                }
                let storage = qualcomm::StorageType::parse(&opts.storage)?;
                qualcomm::qcom_firehose_start_v(&args[2], &args[3], storage)
            })()
        }
        "qcom-flash" => {
            if args.len() < 6 {
                eprintln!("usage: flashpilot-bridge qcom-flash <target> <programmer|auto> <rawprogram.xml> <fw_dir> [--storage auto|emmc|ufs]");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let opts = parse_qcom_options(&args[6..])?;
                if !opts.entries.is_empty() {
                    return Err(crate::error::BridgeError::InvalidArgument(format!(
                        "unexpected argument '{}'",
                        opts.entries[0]
                    )));
                }
                let storage = qualcomm::StorageType::parse(&opts.storage)?;
                qualcomm::qcom_flash_firmware_v(
                    &args[2],
                    Some(&args[3]),
                    &args[4],
                    &args[5],
                    storage,
                )
            })()
        }
        "qcom-flash-one" => {
            if args.len() < 7 {
                eprintln!("usage: flashpilot-bridge qcom-flash-one <target> <partition> <image> <start_sector> <num_sectors> [--no-verify]");
                exit(2);
            }
            let start: u64 = args[5]
                .parse()
                .map_err(|_| {
                    eprintln!("bad start_sector: {}", args[5]);
                    exit(2);
                })
                .unwrap_or(0);
            let count: u64 = args[6]
                .parse()
                .map_err(|_| {
                    eprintln!("bad num_sectors: {}", args[6]);
                    exit(2);
                })
                .unwrap_or(0);
            // Verify-after-write ON by default; --no-verify restores the
            // legacy write+reset behavior. Also: malformed sector numbers
            // are errors, never silent zeros (a zero-sector write is a
            // brick vector).
            let verify = !args.iter().skip(7).any(|a| a == "--no-verify");
            qualcomm::qcom_flash_one_v(
                &args[2],
                &args[3],
                std::path::Path::new(&args[4]),
                start,
                count,
                verify,
            )
        }
        "qcom-verify-part" => {
            // qcom-verify-part <target> <partition=file>...
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge qcom-verify-part <target> <partition=file>...");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let target = args[2].clone();
                let opts = parse_qcom_options(&args[3..])?;
                let mut entries = Vec::new();
                for e in &opts.entries {
                    match e.split_once('=') {
                        Some((part, file)) => entries.push((part.to_string(), file.to_string())),
                        None => {
                            return Err(crate::error::BridgeError::InvalidArgument(format!(
                                "entry must be partition=file, got '{e}'"
                            )))
                        }
                    }
                }
                qualcomm::qcom_verify_part_cli(&target, &entries)
            })()
        }
        "config-show" => {
            let ctx = config::app_config_for_operation(None);
            let summary = config::config_summary(&ctx);
            // also touch default_* helpers so each struct is considered constructed
            let _ = config::default_app_config();
            let _ = config::default_usb_config();
            let _ = config::default_logging_config();
            let _ = config::default_defaults_config();
            let _ = config::default_samsung_config();
            let _ = config::default_mtk_config();
            let _ = config::usb_bulk_timeout(&ctx.config);
            let _ = config::usb_control_timeout(&ctx.config);
            let _ = config::samsung_packet_size(&ctx.samsung);
            let _ = config::mtk_packet_size(&ctx.mtk);
            let _ = config::mtk_da_timeout(&ctx.mtk);
            let _ = crate::config::config_cache_path(&std::path::PathBuf::from("/tmp"));
            let _ = crate::config::ensure_cache_dir(&std::path::PathBuf::from("/tmp"));
            Ok(serde_json::to_string_pretty(&summary).unwrap())
        }
        "mtk-crash-brom" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge mtk-crash-brom <bus:addr> [attempts]");
                exit(2);
            }
            let loc: Vec<&str> = args[2].split(':').collect();
            let (bus, addr) = match (loc.first(), loc.get(1)) {
                (Some(b), Some(a)) => match (b.parse::<u8>(), a.parse::<u8>()) {
                    (Ok(b), Ok(a)) => (b, a),
                    _ => {
                        eprintln!("error: bad bus:addr");
                        exit(2);
                    }
                },
                _ => {
                    eprintln!("error: target must be 'bus:addr'");
                    exit(2);
                }
            };
            let attempts = args
                .get(3)
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(3);
            mtk_exploit::preloader_crash_to_brom_opts(bus, addr, attempts)
        }
        "mtk-bypass-sweep" => {
            if args.len() < 6 {
                eprintln!(
                    "usage: flashpilot-bridge mtk-bypass-sweep <bus:addr> <payload> <var1_hex> <count> [watchdog_hex] [payload_addr_hex] [uart_hex]"
                );
                exit(2);
            }
            let parse_hex = |s: &str, what: &str| -> u32 {
                let t = s.trim().trim_start_matches("0x").trim_start_matches("0X");
                match u32::from_str_radix(t, 16) {
                    Ok(v) => v,
                    Err(_) => {
                        eprintln!("error: bad {what} '{s}' (hex expected)");
                        exit(2);
                    }
                }
            };
            let params = mtk_exploit::BypassSweepParams {
                payload_path: std::path::PathBuf::from(&args[3]),
                var1_start: parse_hex(&args[4], "var1"),
                count: args[5].parse::<u32>().unwrap_or(0),
                watchdog: args
                    .get(6)
                    .map(|s| parse_hex(s, "watchdog"))
                    .unwrap_or(0x1000_7000),
                payload_addr: args
                    .get(7)
                    .map(|s| parse_hex(s, "payload_addr"))
                    .unwrap_or(0x100A00),
                uart: args
                    .get(8)
                    .map(|s| parse_hex(s, "uart"))
                    .unwrap_or(0x1100_2000),
                var0: None,
            };
            mtk_exploit::brom_sweep_var1(&args[2], &params)
        }
        "mtk-preloader-corpus" => Ok(mtk_preloader_corpus::corpus_report()),
        "mtk-preloader-lookup" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge mtk-preloader-lookup <hw_code_hex>");
                exit(2);
            }
            let t = args[2]
                .trim()
                .trim_start_matches("0x")
                .trim_start_matches("0X");
            let hw = match u32::from_str_radix(t, 16) {
                Ok(v) => v,
                Err(_) => {
                    eprintln!("error: bad hw_code '{}' (hex expected)", args[2]);
                    exit(2);
                }
            };
            match mtk_preloader_corpus::lookup(hw) {
                Some(blob) => Ok(serde_json::json!({
                    "hw_code": format!("0x{hw:x}"),
                    "path": blob.path.display().to_string(),
                    "bytes": blob.bytes.len(),
                    "preloader": true,
                })
                .to_string()),
                None => Ok(serde_json::json!({
                    "hw_code": format!("0x{hw:x}"),
                    "path": null,
                    "preloader": false,
                })
                .to_string()),
            }
        }
        "mtk-brom-exploit" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge mtk-brom-exploit <target> <type> [payload]");
                exit(2);
            }
            let payload = args.get(4).map(|s| s.as_str());
            mtk_da::mtk_brom_exploit(&args[2], &args[3], payload)
        }
        // ---------------- Rockchip (MaskROM / loader) ----------------
        "rk-detect" => rockchip::detect(),
        "rk-info" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge rk-info <bus:addr|auto>");
                exit(2);
            }
            rockchip::info_json(&args[2])
        }
        "rk-load" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge rk-load <bus:addr> <soc>");
                eprintln!("  MaskROM only: uploads the bundled DDR init + usbplug for <soc>.");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let set = rockchip_payload::resolve(&args[3])?;
                let new_target =
                    rockchip::upload_boot(&args[2], &set.ddr_bytes, &set.usbplug_bytes)?;
                Ok(serde_json::json!({
                    "soc": set.soc,
                    "ddr": set.ddr.display().to_string(),
                    "usbplug": set.usbplug.display().to_string(),
                    "loader_target": new_target,
                })
                .to_string())
            })()
        }
        "rk-upload" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge rk-upload <bus:addr> <ddr.bin> <usbplug.bin>");
                eprintln!("  MaskROM only: send explicit stage images (no bundled payload lookup).");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let ddr = std::fs::read(&args[3]).map_err(|e| {
                    crate::error::BridgeError::Io(format!("read {}: {e}", args[3]))
                })?;
                let plug = std::fs::read(&args[4]).map_err(|e| {
                    crate::error::BridgeError::Io(format!("read {}: {e}", args[4]))
                })?;
                let new_target = rockchip::upload_boot(&args[2], &ddr, &plug)?;
                Ok(serde_json::json!({
                    "ddr": args[3],
                    "usbplug": args[4],
                    "loader_target": new_target,
                })
                .to_string())
            })()
        }
        "rk-payloads" => Ok(rockchip_payload::list_json()),
        "rk-parts" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge rk-parts <bus:addr> <parameter.txt>");
                exit(2);
            }
            rockchip::parts_json(&args[2], &args[3])
        }
        "rk-read" => {
            if args.len() < 6 {
                eprintln!("usage: flashpilot-bridge rk-read <bus:addr> <start_sector> <count> <out>");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let start = args[3].parse::<u32>().map_err(|_| {
                    crate::error::BridgeError::InvalidArgument("bad start sector".into())
                })?;
                let count = args[4].parse::<u32>().map_err(|_| {
                    crate::error::BridgeError::InvalidArgument("bad sector count".into())
                })?;
                rockchip::read_to_file(&args[2], start, count, &args[5])
            })()
        }
        "rk-write" => {
            if args.len() < 6 {
                eprintln!("usage: flashpilot-bridge rk-write <bus:addr> <start_sector> <file> \"I UNDERSTAND\"");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let start = args[3].parse::<u32>().map_err(|_| {
                    crate::error::BridgeError::InvalidArgument("bad start sector".into())
                })?;
                rockchip::write_from_file(&args[2], start, &args[4], &args[5])
            })()
        }
        "rk-erase" => {
            if args.len() < 6 {
                eprintln!("usage: flashpilot-bridge rk-erase <bus:addr> <start_sector> <count> \"I UNDERSTAND\"");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let start = args[3].parse::<u32>().map_err(|_| {
                    crate::error::BridgeError::InvalidArgument("bad start sector".into())
                })?;
                let count = args[4].parse::<u32>().map_err(|_| {
                    crate::error::BridgeError::InvalidArgument("bad sector count".into())
                })?;
                rockchip::erase_range(&args[2], start, count, &args[5])
            })()
        }
        "rk-dump-part" => {
            if args.len() < 6 {
                eprintln!("usage: flashpilot-bridge rk-dump-part <bus:addr> <parameter.txt> <part> <out>");
                exit(2);
            }
            rockchip::dump_part(&args[2], &args[3], &args[4], &args[5])
        }
        "rk-erase-part" => {
            if args.len() < 6 {
                eprintln!("usage: flashpilot-bridge rk-erase-part <bus:addr> <parameter.txt> <part> \"I UNDERSTAND\"");
                exit(2);
            }
            rockchip::erase_part(&args[2], &args[3], &args[4], &args[5])
        }
        "rk-frp" => {
            if args.len() < 6 {
                eprintln!("usage: flashpilot-bridge rk-frp <bus:addr> <parameter.txt> <backup_dir> \"I UNDERSTAND\"");
                eprintln!("  Clears the platform FRP/lock state: backs up persist, then erases persist + userdata.");
                exit(2);
            }
            rockchip::frp(&args[2], &args[3], &args[4], &args[5])
        }
        "rk-adb-enable" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge rk-adb-enable <bus:addr> <parameter.txt> <out_dir>");
                eprintln!("  Dumps boot.img and prints the ramdisk patch + write-back steps.");
                exit(2);
            }
            rockchip::adb_prepare(&args[2], &args[3], &args[4])
        }
        "rk-reset" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge rk-reset <bus:addr> <normal|maskrom|poweroff|msc|disconnect>");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let opcode = rockchip::reset::parse(&args[3]).ok_or_else(|| {
                    crate::error::BridgeError::InvalidArgument(format!(
                        "unknown reset mode '{}' (normal|maskrom|poweroff|msc|disconnect)",
                        args[3]
                    ))
                })?;
                rockchip::reset_device(&args[2], opcode)
            })()
        }
        "mtk-detect-extended" => mtk_da::mtk_detect_extended(),
        "mtk-mem-probe" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge mtk-mem-probe <target>");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let dev = mtk_da::find_mtk_dev(&args[2])?;
                let (iface, in_ep, out_ep) = mtk::find_bulk(&dev).ok_or("no bulk endpoints")?;
                let sess =
                    mtk::brom_handshake(&dev, iface, in_ep, out_ep).map_err(|e| e.to_string())?;
                mtk::brom_mem_probe(&sess)
            })()
        }
        "mtk-mem-test" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge mtk-mem-test <target>");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let dev = mtk_da::find_mtk_dev(&args[2])?;
                let (iface, in_ep, out_ep) = mtk::find_bulk(&dev).ok_or("no bulk endpoints")?;
                let sess =
                    mtk::brom_handshake(&dev, iface, in_ep, out_ep).map_err(|e| e.to_string())?;
                mtk::brom_mem_test(&sess)
            })()
        }
        "mtk-xflash-probe" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge mtk-xflash-probe <target> <da1> <da2>");
                eprintln!("  EXPERIMENTAL: full stage1->stage2 flow + storage detection.");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let mut xf = mtk_xflash::open_xflash_session(&args[2], &args[3], &args[4])
                    .map_err(|e| crate::error::BridgeError::Protocol(
                        crate::error::ProtocolError::UnexpectedResponse(e)))?;
                xf.reinit();
                let ft = xf.storage.flashtype.clone();
                let plen = (xf.read_packet_length, xf.write_packet_length);
                let chip = xf.chip_id;
                Ok(format!("xflash probe OK: flashtype={}, read_plen={}, write_plen={}, chip_id={:?}",
                    ft, plen.0, plen.1, chip))
            })()
        }
        "mtk-xflash-read" => {
            if args.len() < 7 {
                eprintln!("usage: flashpilot-bridge mtk-xflash-read <target> <da1> <da2> <offset> <length> <out>");
                exit(2);
            }
            let offset = match mtk_da::parse_offset_arg(&args[5]) {
                Ok(v) => v, Err(e) => { eprintln!("error: {e}"); exit(2); }
            };
            let length = match mtk_da::parse_offset_arg(&args[6]) {
                Ok(v) => v, Err(e) => { eprintln!("error: {e}"); exit(2); }
            };
            (|| -> crate::error::Result<String> {
                let xf = mtk_xflash::open_xflash_session(&args[2], &args[3], &args[4])
                    .map_err(|e| crate::error::BridgeError::Protocol(
                        crate::error::ProtocolError::UnexpectedResponse(e)))?;
                let data = xf.readflash(offset, length)
                    .map_err(|e| crate::error::BridgeError::Protocol(
                        crate::error::ProtocolError::UnexpectedResponse(e)))?;
                std::fs::write(&args[7], &data)
                    .map_err(|e| crate::error::BridgeError::Io(format!("write {}: {e}", args[7])))?;
                Ok(format!("xflash read {} bytes -> {}", data.len(), args[7]))
            })()
        }
        "mtk-xflash-write" => {
            if args.len() < 7 {
                eprintln!("usage: flashpilot-bridge mtk-xflash-write <target> <da1> <da2> <offset> <file> --i-understand");
                exit(2);
            }
            if !args.iter().any(|a| a == "--i-understand") {
                eprintln!("refusing to xflash-write without --i-understand");
                exit(2);
            }
            let offset = match mtk_da::parse_offset_arg(&args[5]) {
                Ok(v) => v, Err(e) => { eprintln!("error: {e}"); exit(2); }
            };
            let data = std::fs::read(&args[6])
                .map_err(|e| { eprintln!("read {}: {e}", args[6]); std::process::exit(2); }).unwrap();
            (|| -> crate::error::Result<String> {
                let xf = mtk_xflash::open_xflash_session(&args[2], &args[3], &args[4])
                    .map_err(|e| crate::error::BridgeError::Protocol(
                        crate::error::ProtocolError::UnexpectedResponse(e)))?;
                xf.writeflash(offset, &data)
                    .map_err(|e| crate::error::BridgeError::Protocol(
                        crate::error::ProtocolError::UnexpectedResponse(e)))?;
                Ok(format!("xflash write {} bytes @0x{:x}", data.len(), offset))
            })()
        }
        "mtk-reset" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge mtk-reset <target>");
                exit(2);
            }
            mtk::mtk_reset_device_cli(&args[2])
        }
        "qcom-backup" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge qcom-backup <target> <programmer|auto> <out_dir> [--storage auto|emmc|ufs]");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let opts = parse_qcom_options(&args[5..])?;
                if !opts.entries.is_empty() {
                    return Err(crate::error::BridgeError::InvalidArgument(format!(
                        "unexpected argument '{}'",
                        opts.entries[0]
                    )));
                }
                let storage = qualcomm::StorageType::parse(&opts.storage)?;
                qualcomm::qcom_backup_v(&args[2], Some(&args[3]), &args[4], storage)
            })()
        }
        "qcom-partitions" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge qcom-partitions <target>");
                exit(2);
            }
            qualcomm::qcom_partitions(&args[2])
        }
        "qcom-reboot" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge qcom-reboot <target> <mode>");
                exit(2);
            }
            qualcomm::qcom_reboot(&args[2], &args[3])
        }
        "qcom-info" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge qcom-info <target>");
                exit(2);
            }
            qualcomm::qcom_device_info(&args[2])
        }
        "qcom-frp-reset" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge qcom-frp-reset <target> --i-understand [--programmer <path|auto>] [--wipe-data] [--storage auto|emmc|ufs]");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let opts = parse_qcom_options(&args[3..])?;
                if !opts.entries.is_empty() {
                    return Err(crate::error::BridgeError::InvalidArgument(format!(
                        "unexpected argument '{}'",
                        opts.entries[0]
                    )));
                }
                let storage = qualcomm::StorageType::parse(&opts.storage)?;
                qualcomm::qcom_frp_reset_v(
                    &args[2],
                    opts.programmer.as_deref(),
                    opts.wipe_data,
                    storage,
                    opts.i_understand,
                )
            })()
        }
        "spd-detect" => spd::spd_detect_cli(),
        "spd-info" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge spd-info <target>");
                exit(2);
            }
            spd::spd_info_cli(&args[2])
        }
        "spd-format" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge spd-format <target> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr]");
                exit(2);
            }
            let fdl1_addr = u32::from_str_radix(&args[4].trim_start_matches("0x"), 16)
                .unwrap_or_else(|_| {
                    eprintln!("invalid FDL1 address '{}'", args[4]);
                    exit(2);
                });
            let fdl2 = args.get(5).map(|s| s.as_str());
            let fdl2_addr = args
                .get(6)
                .map(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).unwrap_or(0));
            spd::spd_format_cli(&args[2], &args[3], fdl1_addr, fdl2, fdl2_addr)
        }
        "spd-frp" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge spd-frp <target> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr] --i-understand");
                exit(2);
            }
            let fdl1_addr = u32::from_str_radix(&args[4].trim_start_matches("0x"), 16)
                .unwrap_or_else(|_| {
                    eprintln!("invalid FDL1 address '{}'", args[4]);
                    exit(2);
                });
            (|| -> crate::error::Result<String> {
                let positional: Vec<&str> = args[5..]
                    .iter()
                    .filter(|arg| arg.as_str() != "--i-understand")
                    .map(String::as_str)
                    .collect();
                let confirmed = args[5..].iter().any(|arg| arg == "--i-understand");
                if positional.len() > 2 {
                    return Err(crate::error::BridgeError::InvalidArgument(
                        "spd-frp accepts at most <fdl2> <fdl2_addr> after FDL1".to_string(),
                    ))
                }
                let fdl2 = positional.first().copied();
                let fdl2_addr = positional
                    .get(1)
                    .map(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16))
                    .transpose()
                    .map_err(|_| crate::error::BridgeError::InvalidArgument("invalid FDL2 address".to_string()))?;
                spd::spd_frp_cli(&args[2], &args[3], fdl1_addr, fdl2, fdl2_addr, confirmed)
            })()
        }
        "spd-backup" => {
            if args.len() < 8 {
                eprintln!("usage: flashpilot-bridge spd-backup <target> <fdl1> <fdl1_addr> <fdl2> <fdl2_addr> <out_dir>");
                exit(2);
            }
            let fdl1_addr = u32::from_str_radix(&args[4].trim_start_matches("0x"), 16).unwrap_or(0);
            let fdl2_addr = u32::from_str_radix(&args[6].trim_start_matches("0x"), 16).unwrap_or(0);
            spd::spd_backup_cli(&args[2], &args[3], fdl1_addr, &args[5], fdl2_addr, &args[7])
        }
        "spd-partitions" => {
            if args.len() < 7 {
                eprintln!("usage: flashpilot-bridge spd-partitions <target> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr]");
                exit(2);
            }
            let target = args[2].clone();
            let fdl1 = args[3].clone();
            let fdl1_addr = u32::from_str_radix(&args[4].trim_start_matches("0x"), 16).unwrap_or(0);
            let (fdl2, fdl2_addr) = if args.len() >= 7 && args[5] != "none" {
                let a = u32::from_str_radix(&args[6].trim_start_matches("0x"), 16).unwrap_or(0);
                (Some(args[5].clone()), Some(a))
            } else {
                (None, None)
            };
            spd::spd_partitions_cli(&target, &fdl1, fdl1_addr, fdl2.as_deref(), fdl2_addr)
        }
        "spd-reset" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge spd-reset <target>");
                exit(2);
            }
            spd::spd_reset_cli(&args[2])
        }
        "spd-readback" => {
            // spd-readback <t> <fdl1> <fdl1_addr> <fdl2> [fdl2_addr] <out.pac> [part,part]
            if args.len() < 8 {
                eprintln!("usage: flashpilot-bridge spd-readback <target> <fdl1> <fdl1_addr> <fdl2> [fdl2_addr] <out.pac> [part,part,...]");
                exit(2);
            }
            let target = args[2].clone();
            let fdl1 = args[3].clone();
            let fdl1_addr =
                u32::from_str_radix(args[4].trim_start_matches("0x"), 16).unwrap_or(0x4000_4000);
            let fdl2 = args[5].clone();
            let fdl2_addr = u32::from_str_radix(args[6].trim_start_matches("0x"), 16).ok();
            let out_pac = args[7].clone();
            let only = args.get(8).map(|s| s.as_str());
            spd::spd_readback_cli(&target, &fdl1, fdl1_addr, &fdl2, fdl2_addr, &out_pac, only)
        }
        "spd-spl-patch" => {
            // spd-spl-patch <t> <fdl1> <a1> <fdl2> [a2] <part> <out.img> [--hint 0xA,0xB]
            if args.len() < 9 {
                eprintln!("usage: flashpilot-bridge spd-spl-patch <target> <fdl1> <fdl1_addr> <fdl2> [fdl2_addr] <part> <out.img> [--hint 0xADDR,...]");
                exit(2);
            }
            let target = args[2].clone();
            let fdl1 = args[3].clone();
            let fdl1_addr =
                u32::from_str_radix(args[4].trim_start_matches("0x"), 16).unwrap_or(0x4000_4000);
            let fdl2 = args[5].clone();
            let mut idx = 6;
            let fdl2_addr = if !args[idx].starts_with("--")
                && u32::from_str_radix(args[idx].trim_start_matches("0x"), 16).is_ok()
            {
                let v = u32::from_str_radix(args[idx].trim_start_matches("0x"), 16).ok();
                idx += 1;
                v
            } else {
                None
            };
            let part = args[idx].clone();
            let out_img = args[idx + 1].clone();
            let mut hints: Vec<u32> = Vec::new();
            for a in &args[idx + 2..] {
                if let Some(h) = a.strip_prefix("--hint") {
                    for tok in h.trim_start_matches('=').split(',') {
                        if let Ok(v) = u32::from_str_radix(tok.trim().trim_start_matches("0x"), 16)
                        {
                            hints.push(v);
                        }
                    }
                }
            }
            spd::spd_spl_patch_cli(
                &target, &fdl1, fdl1_addr, &fdl2, fdl2_addr, &part, &out_img, &hints,
            )
        }
        "spd-magic-pack" => {
            // spd-magic-pack <in.img> <out.img> [--load-base 0xB5000000] --patch off=word ...
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge spd-magic-pack <in.img> <out.img> [--load-base 0xADDR] --patch 0xOFF=0xWORD [--patch ...]");
                exit(2);
            }
            let in_img = args[2].clone();
            let out_img = args[3].clone();
            let mut load_base: u32 = 0xB500_0000;
            let mut patch_specs: Vec<String> = Vec::new();
            let mut i = 4;
            while i < args.len() {
                let a = &args[i];
                if a == "--load-base" && i + 1 < args.len() {
                    load_base = u32::from_str_radix(args[i + 1].trim_start_matches("0x"), 16)
                        .unwrap_or(0xB500_0000);
                    i += 2;
                } else if let Some(rest) = a.strip_prefix("--patch") {
                    let spec = rest.trim_start_matches('=').to_string();
                    if spec.is_empty() && i + 1 < args.len() {
                        patch_specs.push(args[i + 1].clone());
                        i += 2;
                    } else {
                        patch_specs.push(spec);
                        i += 1;
                    }
                } else {
                    eprintln!("unknown arg '{a}'");
                    exit(2);
                }
            }
            spd::spd_magic_pack_cli(&in_img, &out_img, load_base, &patch_specs)
        }
        "spd-boot" => {
            // spd-boot <target> <mode> | spd-boot <t> <fdl1> <a1> [fdl2] [a2] <mode>
            // BROM-only path (no FDLs): plain NORMAL_RESET (normal mode only).
            if args.len() == 4 && args[3] == "normal" {
                let dev_target = args[2].clone();
                match spd::spd_reset_cli(&dev_target) {
                    Ok(v) => println!("{v}"),
                    Err(e) => {
                        eprintln!("error: {e}");
                        exit(1);
                    }
                }
                return;
            }
            if args.len() < 8 {
                eprintln!("usage: flashpilot-bridge spd-boot <target> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr] <recovery|fastboot|normal>");
                exit(2);
            }
            let target = args[2].clone();
            let fdl1 = args[3].clone();
            let fdl1_addr =
                u32::from_str_radix(args[4].trim_start_matches("0x"), 16).unwrap_or(0x4000_4000);
            let mut rest = &args[5..];
            let mut fdl2: Option<String> = None;
            let mut fdl2_addr: Option<u32> = None;
            if !rest.is_empty() && !matches!(rest[0].as_str(), "recovery" | "fastboot" | "normal") {
                fdl2 = Some(rest[0].clone());
                rest = &rest[1..];
                if !rest.is_empty()
                    && !matches!(rest[0].as_str(), "recovery" | "fastboot" | "normal")
                {
                    fdl2_addr = u32::from_str_radix(rest[0].trim_start_matches("0x"), 16).ok();
                    rest = &rest[1..];
                }
            }
            let mode = rest.first().cloned().unwrap_or_default();
            spd::spd_boot_cli(&target, &fdl1, fdl1_addr, fdl2.as_deref(), fdl2_addr, &mode)
        }
        "spd-flash" => {
            // spd-flash <target> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr] <part=file>...
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge spd-flash <target> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr] <part=file>...");
                exit(2);
            }
            let target = args[2].clone();
            let fdl1 = args[3].clone();
            let fdl1_addr = u32::from_str_radix(&args[4].trim_start_matches("0x"), 16).unwrap_or(0);
            let mut rest = args[5..].to_vec();
            // Optional [fdl2] [fdl2_addr] pair: the fdl2 value is present and
            // not a partition=file entry, and (if the next token parses as hex
            // or the token is "none") we treat it as the fdl2 path.
            let mut fdl2: Option<String> = None;
            let mut fdl2_addr: Option<u32> = None;
            if !rest.is_empty() && !rest[0].contains('=') && rest[0] != "none" {
                fdl2 = Some(rest.remove(0));
                if !rest.is_empty() && !rest[0].contains('=') {
                    fdl2_addr = Some(
                        u32::from_str_radix(&rest[0].trim_start_matches("0x"), 16).unwrap_or(0),
                    );
                    rest.remove(0);
                }
            }
            // Verify-after-write ON by default; --no-verify restores the
            // legacy write+reset behavior. The flag is filtered out of the
            // entries (it contains no '=' so it would die as a bad entry).
            let verify = !args.iter().any(|a| a == "--no-verify");
            let mut entries: Vec<(String, String)> = Vec::new();
            for tok in &rest {
                if tok == "--no-verify" {
                    continue;
                }
                if let Some(eq) = tok.find('=') {
                    entries.push((tok[..eq].to_string(), tok[eq + 1..].to_string()));
                } else {
                    eprintln!("bad entry '{tok}' (expected partition=file)");
                    exit(2);
                }
            }
            spd::spd_flash_cli_v(
                &target,
                &fdl1,
                fdl1_addr,
                fdl2.as_deref(),
                fdl2_addr,
                &entries,
                verify,
            )
        }
        "spd-flash-pac" => {
            // spd-flash-pac <target> <pac> [--mode flash|frp|backup|erase]
            //                [--out <dir>] [--fdl1-addr 0x..] [--fdl2-addr 0x..] [--no-verify]
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge spd-flash-pac <target> <pac> [--mode flash|frp|backup|erase] [--out <dir>] [--frp-image <img>] [--extra part=file]... [--fdl1-addr 0x..] [--fdl2-addr 0x..] [--no-verify] [--i-understand for frp/erase]");
                exit(2);
            }
            let target = args[2].clone();
            let pac = args[3].clone();
            let mut opts = spd::PacOptions::default();
            let mut i = 4usize;
            while i < args.len() {
                match args[i].as_str() {
                    "--mode" => {
                        i += 1;
                        let raw = args.get(i).map(String::as_str).unwrap_or("");
                        match spd::PacMode::parse(raw) {
                            Ok(m) => opts.mode = m,
                            Err(e) => {
                                eprintln!("{e}");
                                exit(2);
                            }
                        }
                    }
                    "--out" => {
                        i += 1;
                        opts.out = args.get(i).cloned();
                    }
                    "--fdl1-addr" => {
                        i += 1;
                        opts.fdl1_addr = args
                            .get(i)
                            .and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok());
                    }
                    "--fdl2-addr" => {
                        i += 1;
                        opts.fdl2_addr = args
                            .get(i)
                            .and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok());
                    }
                    "--frp-image" => {
                        i += 1;
                        opts.frp_image = args.get(i).cloned();
                    }
                    "--extra" => {
                        i += 1;
                        let raw = args.get(i).map(String::as_str).unwrap_or("");
                        match spd::parse_part_file(raw) {
                            Ok(pair) => opts.extras.push(pair),
                            Err(e) => {
                                eprintln!("{e}");
                                exit(2);
                            }
                        }
                    }
                    "--no-verify" => opts.verify = false,
                    "--i-understand" => opts.i_understand = true,
                    other => {
                        eprintln!("unknown spd-flash-pac option '{other}'");
                        exit(2);
                    }
                }
                i += 1;
            }
            spd::spd_flash_pac_cli(&target, &pac, &opts)
        }
        "adb-devices" => {
            // --no-probe: zero-touch presence listing (server rows +
            // descriptor-triple rows, never open/claim/handshake). Poll,
            // monitor and display paths MUST use this: native probing from
            // a poll loop re-enumerates fragile hardware (USB modems)
            // every cycle. Verified listing (default) stays for flows and
            // explicit operations, which verify per-command anyway.
            if args.iter().any(|a| a == "--no-probe") {
                adb::devices_json_no_probe()
            } else {
                adb::devices_json()
            }
        }
        "flow-list" => flows::flow_list_cli(),
        "flow-run" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge flow-run <key> [serial] [--code CODE] [--partition NAME]");
                exit(2);
            }
            flows::flow_run_cli(&args[2], &args[3..])
        }
        "adb-shell" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge adb-shell <serial|-> <timeout_ms> <cmd...>");
                exit(2);
            }
            let timeout_ms: u64 = match args[3].parse() {
                Ok(v) => v,
                Err(_) => {
                    eprintln!("bad timeout_ms: {}", args[3]);
                    exit(2);
                }
            };
            adb::shell_cli(&args[2], timeout_ms, &args[4..])
        }
        "adb-shell-server" => {
            if args.len() < 5 {
                eprintln!(
                    "usage: flashpilot-bridge adb-shell-server <serial> <timeout_ms> <cmd...>"
                );
                exit(2);
            }
            let timeout_ms: u64 = match args[3].parse() {
                Ok(v) => v,
                Err(_) => {
                    eprintln!("bad timeout_ms: {}", args[3]);
                    exit(2);
                }
            };
            adb::server_shell_cli(&args[2], timeout_ms, &args[4..])
        }
        "adb-pull" => {
            if args.len() != 6 {
                eprintln!(
                    "usage: flashpilot-bridge adb-pull <serial|-> <timeout_ms> <remote> <local>"
                );
                exit(2);
            }
            let timeout_ms: u64 = match args[3].parse() {
                Ok(v) => v,
                Err(_) => {
                    eprintln!("bad timeout_ms: {}", args[3]);
                    exit(2);
                }
            };
            adb::pull_cli(&args[2], timeout_ms, &args[4], &args[5])
        }
        "adb-push" => {
            if args.len() != 6 {
                eprintln!(
                    "usage: flashpilot-bridge adb-push <serial|-> <timeout_ms> <local> <remote>"
                );
                exit(2);
            }
            let timeout_ms: u64 = match args[3].parse() {
                Ok(v) => v,
                Err(_) => {
                    eprintln!("bad timeout_ms: {}", args[3]);
                    exit(2);
                }
            };
            adb::push_cli(&args[2], timeout_ms, &args[4], &args[5])
        }
        "fastboot-devices" => fastboot::fastboot_devices_cli(),
        "pit-parse" => {
            if args.len() != 3 {
                eprintln!("usage: flashpilot-bridge pit-parse <pit_file>");
                exit(2);
            }
            pit::parse_cli(&args[2])
        }
        "pit-health" => {
            if args.len() != 3 {
                eprintln!("usage: flashpilot-bridge pit-health <pit_file>");
                exit(2);
            }
            pit::health_cli(&args[2])
        }
        "pit-model" => {
            if args.len() != 3 {
                eprintln!("usage: flashpilot-bridge pit-model <pit_file>");
                exit(2);
            }
            pit::model_cli(&args[2])
        }
        "pit-find" => {
            if args.len() != 4 {
                eprintln!("usage: flashpilot-bridge pit-find <pit_file> <name>");
                exit(2);
            }
            pit::find_cli(&args[2], &args[3])
        }
        "pit-overlaps" => {
            if args.len() != 3 {
                eprintln!("usage: flashpilot-bridge pit-overlaps <pit_file>");
                exit(2);
            }
            pit::overlaps_cli(&args[2])
        }
        "pac-parse" => {
            if args.len() != 3 {
                eprintln!("usage: flashpilot-bridge pac-parse <pac_file>");
                exit(2);
            }
            pac::parse_cli(&args[2])
        }
        "pac-extract" => {
            if args.len() != 4 {
                eprintln!("usage: flashpilot-bridge pac-extract <pac_file> <out_dir>");
                exit(2);
            }
            pac::extract_cli(&args[2], &args[3])
        }
        "pac-pack" => {
            if args.len() < 4 || args.len() > 5 {
                eprintln!("usage: flashpilot-bridge pac-pack <in_dir> <out_pac> [product]");
                exit(2);
            }
            let product = args.get(4).map(|s| s.as_str()).unwrap_or("");
            pac::pack_cli(&args[2], &args[3], product)
        }
        "boot-info" => {
            if args.len() != 3 {
                eprintln!("usage: flashpilot-bridge boot-info <boot_img>");
                exit(2);
            }
            imgtools::boot_info_cli(&args[2])
        }
        "boot-patch-adb" => {
            if args.len() < 4 {
                eprintln!(
                    "usage: flashpilot-bridge boot-patch-adb <in.img> <out.img> [--prop-file P]"
                );
                exit(2);
            }
            let mut prop: Option<&str> = None;
            let mut i = 4;
            while i < args.len() {
                if args[i] == "--prop-file" && i + 1 < args.len() {
                    prop = Some(&args[i + 1]);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            imgtools::boot_patch_adb_cli(&args[2], &args[3], prop)
        }
        "vbmeta-patch" => {
            if args.len() < 4 || args.len() > 5 {
                eprintln!("usage: flashpilot-bridge vbmeta-patch <in> <out> [flags]");
                exit(2);
            }
            let flags: u32 = args
                .get(4)
                .map(|s| {
                    let t = s.trim_start_matches("0x").trim_start_matches("0X");
                    u32::from_str_radix(t, 16).unwrap_or(0x03)
                })
                .unwrap_or(0x03);
            imgtools::vbmeta_patch_cli(&args[2], &args[3], flags)
        }
        "fastboot-cmd" => {
            if args.len() < 5 {
                eprintln!("usage: flashpilot-bridge fastboot-cmd <vid:pid@bus:addr> <timeout_ms> <cmd...>");
                exit(2);
            }
            let timeout_ms: u64 = match args[3].parse() {
                Ok(v) => v,
                Err(_) => {
                    eprintln!("bad timeout_ms: {}", args[3]);
                    exit(2);
                }
            };
            fastboot::fastboot_cmd_cli(&args[2], timeout_ms, &args[4..])
        }
        "usb-config" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge usb-config <target> <config_index>");
                exit(2);
            }
            let idx: usize = match args[3].parse() {
                Ok(v) => v,
                Err(_) => {
                    eprintln!("bad config index: {}", args[3]);
                    exit(2);
                }
            };
            usb::set_config(&args[2], idx)
        }
        "usb-detach-kernel" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge usb-detach-kernel <target>");
                exit(2);
            }
            usb::detach_kernel_drivers(&args[2])
        }
        "at-send" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge at-send <target> <cmd> [timeout_ms]");
                exit(2);
            }
            let timeout_ms = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(3000);
            at::at_send(&args[2], &args[3], timeout_ms)
        }
        "at-auto-detect" => at::at_auto_detect(),
        "at-kg-unlock" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge at-kg-unlock <target> [timeout_ms]");
                exit(2);
            }
            let timeout_ms = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(4000);
            at::at_kg_unlock(&args[2], timeout_ms)
        }
        "at-fuzz" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge at-fuzz <target> <p1,p2,...> [timeout_ms]");
                exit(2);
            }
            let timeout_ms = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(2000);
            at::at_fuzz(&args[2], &args[3], timeout_ms)
        }
        "at-mdm-disable" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge at-mdm-disable <target> [timeout_ms]");
                exit(2);
            }
            let timeout_ms = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(3500);
            at::at_mdm_disable(&args[2], timeout_ms)
        }
        "at-carrier-unlock" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge at-carrier-unlock <target> [timeout_ms]");
                exit(2);
            }
            let timeout_ms = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(3500);
            at::at_carrier_unlock(&args[2], timeout_ms)
        }
        "unified-flash" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge unified-flash <target> <image>");
                exit(2);
            }
            at::unified_flash(&args[2], &args[3])
        }
        "ai-fingerprint" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge ai-fingerprint <target>");
                exit(2);
            }
            at::ai_fingerprint(&args[2])
        }
        "ai-transcribe" => ai::run(&args[2..]),
        "mtp-info" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge mtp-info <target> [timeout_ms]");
                exit(2);
            }
            let timeout_ms = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(6000);
            mtp::mtp_info(&args[2], timeout_ms)
        }
        "mtp-browser" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge mtp-browser <target> [timeout_ms]");
                exit(2);
            }
            let timeout_ms = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(6000);
            mtp::mtp_browser_launch(&args[2], timeout_ms)
        }
        "odin-connect" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge odin-connect <target>");
                exit(2);
            }
            sam_download::odin_connect(&args[2])
        }
        "odin-pit" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge odin-pit <target> [outfile]");
                exit(2);
            }
            sam_download::odin_pit(&args[2], args.get(3).map(|s| s.as_str()))
        }
        "odin-pit-mtk" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge odin-pit-mtk <target> [outfile]");
                exit(2);
            }
            sam_download::odin_pit_mtk(&args[2], args.get(3).map(|s| s.as_str()))
        }
        "odin-info" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge odin-info <target> <pit_file>");
                exit(2);
            }
            sam_download::odin_info(&args[2], &args[3])
        }
        "odin-model" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge odin-model <target>");
                exit(2);
            }
            sam_download::odin_model(&args[2])
        }
        "odin-flash-tar" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge odin-flash-tar <target> <tar> [--allow-unknown] [--reboot]");
                exit(2);
            }
            let allow_unknown = args.iter().any(|a| a == "--allow-unknown");
            let reboot = args.iter().any(|a| a == "--reboot");
            sam_download::odin_flash_tar(&args[2], &args[3], allow_unknown, reboot)
        }
        "odin-flash" => {
            if args.len() < 6 {
                eprintln!("usage: flashpilot-bridge odin-flash <target> <pit_file> <partition> <image_file>");
                exit(2);
            }
            let image = &args[5];
            sam_download::odin_flash_partition(&args[2], &args[3], &args[4], image)
        }
        "odin-send-pit" => {
            if args.len() < 4 {
                eprintln!(
                    "usage: flashpilot-bridge odin-send-pit <target> <pit_file> \
                     [--i-understand] [--dry-run] [--no-backup] [--backup <dir>]"
                );
                exit(2);
            }
            let mut pit_opts = sam_download::OdinPitOptions::default();
            let mut i = 4;
            while i < args.len() {
                match args[i].as_str() {
                    "--i-understand" => pit_opts.i_understand = true,
                    "--dry-run" => pit_opts.dry_run = true,
                    "--no-backup" => pit_opts.no_backup = true,
                    "--backup" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("error: --backup needs a directory");
                            exit(2);
                        }
                        pit_opts.backup_dir = Some(args[i].clone());
                    }
                    other => {
                        eprintln!(
                            "error: unknown option '{other}' (expected --i-understand, --dry-run, \
                             --no-backup, --backup <dir>)"
                        );
                        exit(2);
                    }
                }
                i += 1;
            }
            sam_download::odin_send_pit_opts(&args[2], &args[3], &pit_opts)
        }
        "odin-erase-userdata" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge odin-erase-userdata <target> --i-understand [--dry-run]");
                exit(2);
            }
            let (i_understand, dry_run) = match parse_odin_protocol_flags(&args[3..], true) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: {e}");
                    exit(2);
                }
            };
            sam_download::odin_erase_userdata(&args[2], i_understand, dry_run)
        }
        "odin-t-flash" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge odin-t-flash <target> [--dry-run]");
                exit(2);
            }
            let (_i_understand, dry_run) = match parse_odin_protocol_flags(&args[3..], false) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: {e}");
                    exit(2);
                }
            };
            sam_download::odin_t_flash(&args[2], dry_run)
        }
        "odin-set-sales-code" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge odin-set-sales-code <target> <3-char-code> --i-understand [--dry-run]");
                exit(2);
            }
            let (i_understand, dry_run) = match parse_odin_protocol_flags(&args[4..], true) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: {e}");
                    exit(2);
                }
            };
            sam_download::odin_set_sales_code(&args[2], &args[3], i_understand, dry_run)
        }
        "odin-reboot-download" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge odin-reboot-download <target> [--dry-run]");
                exit(2);
            }
            let (_i_understand, dry_run) = match parse_odin_protocol_flags(&args[3..], false) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: {e}");
                    exit(2);
                }
            };
            sam_download::odin_reboot_download(&args[2], dry_run)
        }
        "usb-claim-test" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge usb-claim-test <vid:pid@bus:addr>");
                exit(2);
            }
            usb::claim_test(&args[2])
        }
        "verify-target" => {
            if args.len() < 4 {
                eprintln!(
                    "usage: flashpilot-bridge verify-target <vid:pid@bus:addr|bus:addr> <serial|->"
                );
                eprintln!("  Zero-touch identity check: the stored target must still");
                eprintln!("  belong to the same device (serial match). A different");
                eprintln!("  serial at the address = device replaced — never follow.");
                exit(2);
            }
            usb::verify_target_identity(&args[2], &args[3])
        }
        "usb-reset" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge usb-reset <vid:pid@bus:addr>");
                exit(2);
            }
            usb::usb_reset(&args[2])
        }
        #[cfg(target_os = "linux")]
        "usb-watch" => {
            if args.len() > 2 && args.iter().any(|a| a == "--help" || a == "-h") {
                eprintln!("usage: flashpilot-bridge usb-watch [--seconds N]");
                eprintln!("  Streams one JSON line per USB/tty hotplug event");
                eprintln!("  {{event,kind,vid,pid,node,source}} for N seconds (default 30),");
                eprintln!("  then a summary line. udevadm primary, dmesg fallback.");
                exit(2);
            }
            match parse_usb_watch_seconds(&args[2..]) {
                Ok(seconds) => usb::monitor::usb_watch(seconds),
                Err(e) => {
                    eprintln!("usage: flashpilot-bridge usb-watch [--seconds N]");
                    eprintln!("  {e}");
                    exit(2);
                }
            }
        }
        #[cfg(target_os = "linux")]
        "serial-list" => usb::serial::serial_discover_json(),
        #[cfg(target_os = "linux")]
        "serial-session" => {
            if args.len() < 3 || args.len() > 4 {
                eprintln!("usage: flashpilot-bridge serial-session <port> [baud]");
                eprintln!("  JSON lines on stdin: {{\"cmd\":\"read\",\"len\":N,\"timeout_ms\":M}} |");
                eprintln!("  {{\"cmd\":\"write\",\"data\":\"...\"|\"data_b64\":\"...\"}} | {{\"cmd\":\"close\"}}.");
                eprintln!("  One reply line per request; port stays open across requests.");
                exit(2);
            }
            let baud: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(115200);
            usb::serial::serial_session(&args[2], baud)
        }
        #[cfg(target_os = "linux")]
        "serial-poke" => {
            if args.len() < 3 || args.len() > 6 {
                eprintln!("usage: flashpilot-bridge serial-poke <port> [baud] [cmd] [reply_ms]");
                eprintln!("  One-shot probe: sends <cmd> (+CR/LF), reads one reply window, closes.");
                eprintln!("  Defaults: baud 115200, cmd 'AT', reply_ms 800.");
                exit(2);
            }
            let baud: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(115200);
            let cmd = args.get(4).cloned().unwrap_or_else(|| "AT".to_string());
            let reply_ms: u64 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(800);
            usb::serial::serial_poke(&args[2], baud, &cmd, reply_ms)
        }
        "emmc-host" => hostinfo::emmc_host_cli(),
        "setup-check" => {
            let with_apple = args.iter().any(|a| a == "--apple");
            sam_setup::setup_check(with_apple)
        }
        "apple-detect" => apple::apple_detect_cli(),
        "apple-info" => apple::apple_info_cli(),
        "detect-retry" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge detect-retry <port-path> [timeout_secs]");
                eprintln!("  <port-path>  stable port path of a previously-seen device (e.g. 1-2)");
                eprintln!("  Rescans; if the port is present but wedged (busy) a USB port reset");
                eprintln!("  is sent and re-enumeration is awaited. Absent ports are never reset.");
                exit(2);
            }
            let timeout: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(8);
            usb::detect_retry(&args[2], timeout)
        }
        "detect-merged" => {
            if args.len() > 3 {
                eprintln!("usage: flashpilot-bridge detect-merged [--vid 0xXXXX]");
                exit(2);
            }
            let vid_filter = args
                .iter()
                .skip(2)
                .find(|s| s.starts_with("--vid"))
                .and_then(|s| {
                    s.strip_prefix("--vid=")
                        .or_else(|| s.strip_prefix("--vid"))
                        .and_then(|s| u16::from_str_radix(s.trim_start_matches("0x"), 16).ok())
                });
            devices::list_devices_filtered_vid(vid_filter)
        }
        "download-mode-device" => {
            if args.len() > 3 {
                eprintln!("usage: flashpilot-bridge download-mode-device [key]");
                exit(2);
            }
            devices::download_mode_device_cli(args.get(2).map(|s| s.as_str()))
        }
        "firmware-model" => {
            if args.len() != 3 {
                eprintln!("usage: flashpilot-bridge firmware-model <filename>");
                exit(2);
            }
            devices::firmware_model_cli(&args[2])
        }
        "model-match" => {
            if args.len() != 4 {
                eprintln!("usage: flashpilot-bridge model-match <a> <b>");
                exit(2);
            }
            devices::model_match_cli(&args[2], &args[3])
        }
        "resolve-transport" => {
            if args.len() != 3 {
                eprintln!("usage: flashpilot-bridge resolve-transport <device-key>");
                exit(2);
            }
            match device::StableDeviceIdentity::parse(&args[2]) {
                None => Err(crate::error::BridgeError::InvalidArgument(
                    "unparseable device key".to_string(),
                )),
                Some(ident) => device::resolve_transport(&ident)
                    .map(|t| format!("{:04x}:{:04x}@{}:{}", t.vid, t.pid, t.bus, t.addr)),
            }
        }
        "odin-agent" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge odin-agent <target>");
                exit(2);
            }
            sam_download::odin_agent(&args[2])
        }
        "actions-for" => {
            if args.len() < 3 {
                eprintln!("usage: flashpilot-bridge actions-for <device-key>");
                eprintln!(
                    "  device-key: adb:<serial> | usb:<port-path> | usb:<vid>:<pid>@<bus>:<addr>"
                );
                exit(2);
            }
            device::actions_for_key(&args[2])
        }
        "validate-action" => {
            if args.len() < 4 {
                eprintln!("usage: flashpilot-bridge validate-action <device-key> <action-id>");
                exit(2);
            }
            (|| -> crate::error::Result<String> {
                let profile = device::profile_for_key(&args[2])?;
                let def = device::validate_action(&profile, &args[3])?;
                Ok(serde_json::json!({
                    "allowed": true,
                    "key": profile.key,
                    "action": {"id": def.id, "display_name": def.display_name},
                })
                .to_string())
            })()
        }
        "odin-flash-multi" => {
            if args.len() < 6 {
                eprintln!("usage: flashpilot-bridge odin-flash-multi <target> <pit_file> <reboot:0|1> <part=file> [part=file ...]");
                exit(2);
            }
            let reboot = args[4] == "1";
            let mut files: Vec<(String, String)> = Vec::new();
            for spec in &args[5..] {
                match spec.split_once('=') {
                    Some((p, f)) => files.push((p.to_string(), f.to_string())),
                    None => {
                        eprintln!("error: expected partition=file, got '{spec}'");
                        exit(2);
                    }
                }
            }
            let refs: Vec<(&str, &str)> = files
                .iter()
                .map(|(p, f)| (p.as_str(), f.as_str()))
                .collect();
            sam_download::odin_flash_multi(&args[2], &args[3], &refs, reboot)
        }
        other => {
            eprintln!("unknown command: {other}");
            exit(2);
        }
    };

    match result {
        Ok(out) => println!("{out}"),
        Err(e) => {
            // Device identity context: every error line names the device
            // reference it ran against, so concurrent-device logs answer
            // "which device did this fail on". Explicit allowlist — file
            // paths must never be sniffed as device targets.
            if let Some(dev) =
                device_arg(args.get(1).map(|s| s.as_str()).unwrap_or(""), args.get(2))
            {
                eprintln!("error: {e} [device {dev}]");
            } else {
                eprintln!("error: {e}");
            }
            // Actionable explanation: convert raw protocol/USB errors into
            // (why, fix) pairs so users know what to do next. Rockchip speaks
            // a different loader, so it gets its own guidance instead of the
            // Samsung download-mode text.
            let hint = if args
                .get(1)
                .map(|c| c.starts_with("rk-"))
                .unwrap_or(false)
            {
                rockchip::render_hint(&e.to_string())
            } else {
                sam_errors::render(&e.to_string())
            };
            if !hint.is_empty() {
                eprintln!("{hint}");
            }
            exit(1);
        }
    }
}

/// Options shared by the Qualcomm EDL subcommands. Everything that is not a
/// flag lands in `entries` so per-command positionals keep working.
#[derive(Debug, Default)]
struct QcomCliOptions {
    programmer: Option<String>,
    storage: String,
    wipe_data: bool,
    i_understand: bool,
    entries: Vec<String>,
}

/// Parse `usb-watch` flags: `--seconds N` / `--seconds=N`, anything else is
/// an error. Returns the watch duration (default 30 s).
#[cfg(target_os = "linux")]
fn parse_usb_watch_seconds(raw: &[String]) -> std::result::Result<u64, String> {
    let mut seconds: u64 = 30;
    let mut i = 0;
    while i < raw.len() {
        let arg = raw[i].as_str();
        if arg == "--seconds" {
            match raw.get(i + 1).and_then(|s| s.parse().ok()) {
                Some(v) => {
                    seconds = v;
                    i += 2;
                }
                None => return Err("--seconds needs a number".to_string()),
            }
        } else if let Some(rest) = arg.strip_prefix("--seconds=") {
            match rest.parse() {
                Ok(v) => {
                    seconds = v;
                    i += 1;
                }
                Err(_) => return Err(format!("--seconds needs a number (got '{rest}')")),
            }
        } else {
            return Err(format!("unknown argument '{arg}'"));
        }
    }
    Ok(seconds)
}

/// Parse a command's acknowledgement-only options, rejecting typos rather
/// than silently treating them as positional arguments.
fn parse_ack_flags(raw: &[String]) -> crate::error::Result<bool> {
    let mut confirmed = false;
    for arg in raw {
        if arg == "--i-understand" {
            confirmed = true;
        } else {
            return Err(crate::error::BridgeError::InvalidArgument(format!(
                "unknown option '{arg}' (expected --i-understand)"
            )));
        }
    }
    Ok(confirmed)
}

/// Parse the standalone Odin protocol command flags. `allow_ack` is false for
/// reboot-download, which does not take the destructive `--i-understand` ack.
fn parse_odin_protocol_flags(
    raw: &[String],
    allow_ack: bool,
) -> std::result::Result<(bool, bool), String> {
    let mut i_understand = false;
    let mut dry_run = false;
    for arg in raw {
        match arg.as_str() {
            "--i-understand" if allow_ack => i_understand = true,
            "--dry-run" => dry_run = true,
            other if other == "--i-understand" => {
                return Err("--i-understand is not valid for this command".to_string())
            }
            other => return Err(format!("unknown option '{other}'")),
        }
    }
    Ok((i_understand, dry_run))
}

fn parse_qcom_options(raw: &[String]) -> crate::error::Result<QcomCliOptions> {
    let mut opts = QcomCliOptions {
        storage: "auto".to_string(),
        ..Default::default()
    };
    let mut i = 0;
    while i < raw.len() {
        let arg = &raw[i];
        match arg.as_str() {
            "--wipe-data" => opts.wipe_data = true,
            "--i-understand" => opts.i_understand = true,
            "--programmer" => {
                i += 1;
                let value = raw.get(i).ok_or_else(|| {
                    crate::error::BridgeError::InvalidArgument(
                        "--programmer needs a path or 'auto'".to_string(),
                    )
                })?;
                opts.programmer = Some(value.clone());
            }
            "--storage" => {
                i += 1;
                let value = raw.get(i).ok_or_else(|| {
                    crate::error::BridgeError::InvalidArgument(
                        "--storage needs auto|emmc|ufs".to_string(),
                    )
                })?;
                opts.storage = value.clone();
            }
            other if other.starts_with("--programmer=") => {
                opts.programmer = Some(other["--programmer=".len()..].to_string());
            }
            other if other.starts_with("--storage=") => {
                opts.storage = other["--storage=".len()..].to_string();
            }
            other if other.starts_with("--") => {
                return Err(crate::error::BridgeError::InvalidArgument(format!(
                    "unknown option '{other}'"
                )));
            }
            other => opts.entries.push(other.to_string()),
        }
        i += 1;
    }
    Ok(opts)
}

/// `args[2]` is a device reference for these commands (target, serial or
/// key). Returns it for error-line context. Keep in sync with the dispatch
/// above; commands not listed get no context (safe default).
fn device_arg(cmd: &str, arg2: Option<&String>) -> Option<String> {
    let takes_device = matches!(
        cmd,
        "claim-test"
            | "bulk-send"
            | "bulk-session"
            | "mtk-da-upload"
            | "mtk-flash"
            | "mtk-backup"
            | "mtk-gpt"
            | "mtk-flash-part"
            | "mtk-flash-samsung"
            | "mtk-read-part"
            | "mtk-verify-part"
            | "mtk-frp"
            | "mtk-frp-gpt"
            | "mtk-frp-brom"
            | "mtk-backup-gpt"
            | "mtk-restore-gpt"
            | "mtk-clone-part"
            | "mtk-raw-read"
            | "mtk-raw-write"
            | "mtk-da2-upload"
            | "mtk-flash-auto"
            | "mtk-screen-lock"
            | "mtk-adb-enable"
            | "mtk-reboot"
            | "mtk-emergency"
            | "mtk-bypass"
            | "mtk-emergency-mode"
            | "mtk-exploit"
            | "mtk-crash-brom"
            | "mtk-bypass-sweep"
            | "rk-info"
            | "rk-load"
            | "rk-upload"
            | "rk-parts"
            | "rk-read"
            | "rk-write"
            | "rk-erase"
            | "rk-dump-part"
            | "rk-erase-part"
            | "rk-frp"
            | "rk-adb-enable"
            | "rk-reset"
            | "mtk-brom-exploit"
            | "mtk-brom-dump"
            | "mtk-mem-probe"
            | "mtk-mem-test"
            | "mtk-xflash-probe"
            | "mtk-xflash-read"
            | "mtk-xflash-write"
            | "mtk-reset"
            | "qcom-sahara"
            | "qcom-firehose"
            | "qcom-flash"
            | "qcom-flash-one"
            | "qcom-verify-part"
            | "qcom-backup"
            | "qcom-partitions"
            | "qcom-reboot"
            | "qcom-info"
            | "qcom-frp-reset"
            | "spd-info"
            | "spd-format"
            | "spd-frp"
            | "spd-backup"
            | "spd-partitions"
            | "spd-reset"
            | "spd-readback"
            | "spd-boot"
            | "spd-flash"
            | "spd-flash-pac"
            | "adb-shell"
            | "adb-pull"
            | "adb-push"
            | "fastboot-cmd"
            | "usb-config"
            | "usb-detach-kernel"
            | "usb-reset"
            | "usb-claim-test"
            // args[2] is a /dev/tty port path for these — naming it in error
            // lines is exactly the multi-device context this list exists for.
            | "serial-session"
            | "serial-poke"
            | "at-send"
            | "at-kg-unlock"
            | "at-mdm-disable"
            | "at-carrier-unlock"
            | "odin-connect"
            | "odin-pit"
            | "odin-pit-mtk"
            | "odin-info"
            | "odin-model"
            | "odin-flash-tar"
            | "odin-flash"
            | "odin-send-pit"
            | "odin-erase-userdata"
            | "odin-t-flash"
            | "odin-set-sales-code"
            | "odin-reboot-download"
            | "odin-agent"
            | "odin-flash-multi"
            | "actions-for"
            | "validate-action"
    );
    if takes_device {
        arg2.cloned()
    } else {
        None
    }
}
#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn qcom_options_parse_programmer_storage_and_wipe() {
        let raw: Vec<String> = [
            "--programmer",
            "/tmp/prog.mbn",
            "--storage=ufs",
            "--wipe-data",
            "frp=frp.img",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let opts = parse_qcom_options(&raw).unwrap();
        assert_eq!(opts.programmer.as_deref(), Some("/tmp/prog.mbn"));
        assert_eq!(opts.storage, "ufs");
        assert!(opts.wipe_data);
        assert_eq!(opts.entries, ["frp=frp.img"]);
    }

    #[test]
    fn qcom_options_default_to_auto_and_reject_unknown_flags() {
        let opts = parse_qcom_options(&[]).unwrap();
        assert_eq!(opts.storage, "auto");
        assert!(opts.programmer.is_none());
        assert!(!opts.wipe_data);
        assert!(opts.entries.is_empty());

        let unknown = vec!["--bogus".to_string()];
        assert!(parse_qcom_options(&unknown).is_err());
        let missing_value = vec!["--storage".to_string()];
        assert!(parse_qcom_options(&missing_value).is_err());
        let auto_programmer = vec!["--programmer=auto".to_string()];
        assert_eq!(
            parse_qcom_options(&auto_programmer)
                .unwrap()
                .programmer
                .as_deref(),
            Some("auto")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn usb_watch_seconds_parse_defaults_flags_and_rejects() {
        let arg = |s: &str| s.to_string();
        // Default when no flags.
        assert_eq!(parse_usb_watch_seconds(&[]).unwrap(), 30);
        // --seconds N as two args (the form `usb-watch --seconds 2` uses —
        // an earlier arity check rejected exactly this).
        assert_eq!(
            parse_usb_watch_seconds(&[arg("--seconds"), arg("2")]).unwrap(),
            2
        );
        // --seconds=N single-arg form.
        assert_eq!(parse_usb_watch_seconds(&[arg("--seconds=45")]).unwrap(), 45);
        // Error paths: missing value, non-numeric value, unknown flag.
        assert!(parse_usb_watch_seconds(&[arg("--seconds")]).is_err());
        assert!(parse_usb_watch_seconds(&[arg("--seconds"), arg("soon")]).is_err());
        assert_eq!(
            parse_usb_watch_seconds(&[arg("--bogus")]).unwrap_err(),
            "unknown argument '--bogus'"
        );
    }

    #[test]
    fn odin_protocol_flags_parse_ack_and_dry_run() {
        let ack = vec!["--i-understand".to_string(), "--dry-run".to_string()];
        assert_eq!(parse_odin_protocol_flags(&ack, true).unwrap(), (true, true));
        assert!(parse_odin_protocol_flags(&ack, false).is_err());
        let dry = vec!["--dry-run".to_string()];
        assert_eq!(parse_odin_protocol_flags(&dry, true).unwrap(), (false, true));
        let bad = vec!["--bogus".to_string()];
        assert!(parse_odin_protocol_flags(&bad, true).is_err());
    }
}

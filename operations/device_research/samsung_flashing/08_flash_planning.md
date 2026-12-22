# 08 — Flash planning

Reference mapping: **EnneaODIN**. FlashPilot implementation:
`src/sam_download.rs::odin_flash_tar`, `odin_flash_multi`,
`odin_flash_partition`, `flash_one_partition_ext`, and preflight/flow code in
`src/flows.rs`.

## Reference implementation: EnneaODIN

From `OdinCore/Flash/FlashPlanner.cs`, `FlashPlan.cs`, `FlashRunner.cs`,
`FlashOptions.cs`, and `OdinCore/Protocol/OdinSession.cs`:

### Planning (`FlashPlanner.Build`)

1. **Digest gate first.** Each package digest is checked; a damaged digest
   throws before any wire write. Missing digest produces a warning, not a
   silent pass.
2. **PIT selection.** Repartitioning uses the user-supplied PIT, or the first
   PIT member inside the firmware. Repartition without a PIT fails. A local PIT
   supplied without repartition must match the device PIT; mismatch aborts.
3. **Resolve table.** When repartitioning, images resolve against the *new*
   PIT; otherwise against the device PIT.
4. **Member iteration.** Members are processed in slot/archive order.
   - PIT members are skipped as partitions (uploaded separately by the runner).
   - Any member whose path contains a `meta-data` component (case-insensitive)
     is skipped as bundle metadata.
   - Resolution order:
     1. PIT `flash_filename` exact match against the archive member name;
     2. same with `.md5`/`.lz4` suffixes stripped;
     3. partition name (minus final extension) case-insensitively.
   - Unresolved members are collected and are **blocking** (not silently
     skipped).
5. **Validation checks (`Check`)**:
   - Image size vs PIT partition size (`block_count * block_size`), unless
     size checks are skipped or T-Flash is enabled;
   - warning for PIT read-only target attributes;
   - duplicate partition targets are detected and only the **last** image is
     kept (matching real Samsung packages where AP and CSC both contain
     `vbmeta`), with a warning naming all images and the chosen one.
6. **Plan result** carries ordered items, unresolved list, repartition flag,
   PIT, total bytes, and warnings. `FlashOptions` includes skip targets, size
   check skip, T-Flash, erase, sales code, reboot mode, verify flags, etc.
7. **Manual plan** (`BuildManual`) matches typed partition names exactly
   case-insensitively and disallows repartition.

### Execution (`FlashRunner`)

- Enables T-Flash first if requested.
- Sends `plan.WireTotalBytes` once.
- Uploads repartition PIT if planned.
- Flashes partitions sequentially, stopping at first failure.
- Reports per-partition progress/success; cancellation warning explicitly says
  a partition may be partially written and the session is still open.
- Success requires every planned item acknowledged and the PIT uploaded if
  planned.

Strength: this is the clearest safety-first planner in the reference set.

Weaknesses: C# stack over vendored Heimdall; plan/runner still depend on the
protocol session's recovery behavior; dynamic-super size checking is not as
deep as samloader-rs.

## FlashPilot implementation

**Evidence scope:** the live-device findings below apply to the Samsung devices,
firmware and bootloader traces that produced them. They are not proof that every
Galaxy model or firmware accepts the same ordering, final-size semantics, or
session-final behavior.

### `odin_flash_tar`

1. Stages archive via `fwtar::prepare_archive` (MD5 check, extract, LZ4/zstd,
   sparse expand).
2. Opens device, handshake, begins session, dumps device PIT.
3. **Model heuristic:** extracts `SM-...` or `AxxxF` token from the archive
   filename, compares alphanumeric core to PIT header model; mismatch refuses
   before writes; skips if either missing.
4. Maps each staged member by `pit::normalize_part_name` (lowercase, strip
   stacked image/container suffixes) and `find_pit_entry` (raw partition name
   or flash filename).
5. Unknown members: refused unless `allow_unknown`; flow calls with
   `allow_unknown=false`.
6. Sorts `up_param` last, `userdata` near-last, preserving other order; forces
   `up_param` last for a live-device bug where its commit poisons the next
   write.
7. Computes grand total bytes once, sends `SetTotalBytes` once, sends no
   external PIT during a normal flash (live-device finding: pushing external
   PIT causes `PitComplete` failure and prevents hash-table rebuild).
8. Flashes sequentially; `session_last` makes `is_last=1` only for the final
   partition; `boot_update` set for bootloader partitions; `efs_clear` default
   0; `EndSequence -5` retries with exponential backoff.
9. EndSession/reboot nonfatal unless `ODIN_STRICT=1`; removes workdir.

### `odin_flash_multi` and `odin_flash_partition`

- `odin_flash_multi`: takes a local PIT + explicit `partition=file` list,
  computes total, opens one session, sends grand total once, flashes each
  sequentially with `session_last` on final, optionally reboots.
- `odin_flash_partition`: single partition in its own session.
- Both are less preflighted than `odin_flash_tar`: no PIT health validation,
  no model check, no image-vs-partition size check, no normalization/dedup
  (they call `find_pit_entry` with the caller's exact name).

### FlashPilot strengths

- Grand-total-once and no-external-PIT-during-normal-flash are important
  live-device corrections not present in older reference flows.
- `up_param` last, `session_last` `is_last`, and `boot_update` fix real
  bootloops/secure-check failures.
- Unknown-member refusal is safer than silent skipping.
- Archive staging and model preflight happen before writes.
- Sequential stop at first failure; cleanup of workdir; optional reboot.

### FlashPilot gaps vs EnneaODIN

1. **No pure planning phase.** Stage/open/session/PIT dump happen before
   mapping; a dry-run plan cannot be produced without touching the device.
2. **No PIT health validation on the device PIT** used for mapping (see area
   04/06).
3. **No partition-size check** (EnneaODIN's `Check`); bootloader may reject
   late or write beyond intended capacity.
4. **Case/suffix lookup inconsistency** can cause false unresolved members or
   incorrect mapping for uppercase PITs.
5. **No metadata skip**: `meta-data/...` members become unknown and block the
   flash. Real Samsung packages routinely contain `meta-data/fota.zip`.
6. **No duplicate-target dedup/warning**: AP/CSC `vbmeta` (or similar) is
   written twice instead of keeping last with a warning.
7. **No explicit skip-target list**, no T-Flash, no sales-code, no erase
   userdata, no verify flags, no repartition planning.
8. **No `super_used_size`/DDP capacity check** for dynamic partitions.
9. **No all-or-nothing plan display** in the GUI showing what will be
   skipped/reordered/dropped before confirmation (flow prints only a summary
   line).
10. **Model check is heuristic** and can be skipped; it is not a PIT/member
    compatibility proof.

## Engineering verdict

EnneaODIN's planner is the right target model: validate inputs, resolve every
member explicitly with a documented order, decide duplicates/skips before any
write, and make unresolved/size failures blocking. FlashPilot has better
live-device protocol ordering fixes; those should be preserved as execution
rules while adopting an EnneaODIN-style `prepare()`/`plan()` phase. In the
short term, adding partition-size checks, metadata skipping, duplicate-target
last-wins handling, and normalized PIT matching would materially improve
safety and compatibility.

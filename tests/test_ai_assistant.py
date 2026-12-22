"""FlashPilot Assistant — local, text-based, knowledge-grounded."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from python.core.ai import assistant, retrieval


def _flows_file(path, job: str = "Frp") -> None:
    path.write_text(
        f'flow!("frp_adb", "Remove FRP (ADB)", "{job}", "ADB")\n'
        'flow!("frp_brom", "Remove FRP (BROM)", "Frp", "MTK")\n',
        encoding="utf-8",
    )


def test_assistant_answers_from_the_corpus(tmp_path):
    idx = retrieval.build_combined([str(tmp_path)], None)
    adv = assistant.FlashPilotAssistant(index=idx)
    answer = adv.ask("brom preloader da")
    # The temp corpus has no such content -> not complete.
    assert answer.complete is False
    assert answer.answer == ""


def test_assistant_cites_sources_and_is_complete_when_relevant(tmp_path):
    ops = tmp_path / "operations"
    ops.mkdir()
    (ops / "frp" / "index.md").parent.mkdir(parents=True, exist_ok=True)
    (ops / "frp" / "index.md").write_text(
        "# FRP\n\nUse the ADB setup wizard path after authorization.\n", encoding="utf-8"
    )
    idx = retrieval.build_combined([str(tmp_path)], None)
    adv = assistant.FlashPilotAssistant(index=idx)
    answer = adv.ask("adb frp setup wizard authorization")
    assert answer.complete is True
    assert "[operations/frp/index.md" in answer.answer
    assert answer.sources
    assert answer.sources[0].startswith("operations/")
    assert answer.confidence > 0


def test_assistant_without_index_is_not_complete():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.ask("what flows exist?")
    assert answer.complete is False
    assert answer.answer == ""
    assert answer.sources == []


def test_assistant_empty_question_is_not_complete():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.ask("   ")
    assert answer.complete is False


def test_assistant_answers_flow_key_mentions_via_flow_chunks(tmp_path):
    flows = tmp_path / "flows.rs"
    _flows_file(flows)
    idx = retrieval.build_combined([str(tmp_path)], str(flows))
    adv = assistant.FlashPilotAssistant(index=idx)
    answer = adv.ask("what does frp_adb do?")
    assert answer.complete is True
    assert "src/flows.rs" in answer.answer
    assert any(s.startswith("src/") for s in answer.sources)


def test_assistant_corrects_a_wrong_flow_key_to_the_real_one(tmp_path):
    flows = tmp_path / "flows.rs"
    flows.write_text(
        'flow!("adb_frp", "ADB FRP clear", "Remove FRP", "ADB")\n',
        encoding="utf-8",
    )
    idx = retrieval.build_combined([str(tmp_path)], str(flows))
    adv = assistant.FlashPilotAssistant(
        index=idx,
        flows=[{"key": "adb_frp", "label": "ADB FRP clear", "job": "Remove FRP", "mode": "ADB"}],
    )
    answer = adv.ask("what does frp_adb do?")
    assert answer.complete is True
    assert any("Command correction" in c for c in answer.corrections)
    assert any("adb_frp" in c for c in answer.corrections)


def test_assistant_grounds_the_answer_in_matched_failure_causes(tmp_path):
    ops = tmp_path / "operations"
    (ops / "adb").mkdir(parents=True)
    (ops / "adb" / "index.md").write_text(
        "# ADB setup\n\nAuthorize USB debugging before any ADB flow.\n", encoding="utf-8"
    )
    idx = retrieval.build_combined([str(tmp_path)], None)
    adv = assistant.FlashPilotAssistant(index=idx)
    answer = adv.ask("why did the adb frp flow fail?", log_tail="error: not authorized")
    assert answer.complete is True
    assert "ADB is not authorised on the device" in answer.answer
    assert "Authorize USB debugging" in answer.answer


def test_assistant_includes_device_context_for_connection_questions(tmp_path):
    ops = tmp_path / "operations"
    ops.mkdir()
    (ops / "index.md").write_text("# Operations\n\nGeneral notes.\n", encoding="utf-8")
    idx = retrieval.build_combined([str(tmp_path)], None)
    adv = assistant.FlashPilotAssistant(index=idx)
    answer = adv.ask(
        "is adb connected to the phone?",
        device={"adb": "connected", "model": "SM-S911B"},
    )
    assert answer.complete is True
    assert "ADB status: connected" in answer.answer
    assert "Model: SM-S911B" in answer.answer


def test_assistant_from_default_uses_the_real_corpus():
    adv = assistant.FlashPilotAssistant.from_default()
    assert adv.index is not None
    assert len(adv.index) > 0
    answer = adv.ask("odin download mode frp")
    # The real repo corpus is large; some retrieval should happen.
    assert isinstance(answer.sources, list)


def test_assistant_intent_classifies_small_talk():
    adv = assistant.FlashPilotAssistant(index=None)
    assert adv.intent("hello") == "greeting"
    assert adv.intent("hey FlashPilot") == "greeting"
    assert adv.intent("good morning") == "greeting"
    assert adv.intent("thanks") == "farewell"
    assert adv.intent("what can you do?") == "capability"
    assert adv.intent("who won the football world cup in 2022?") == "off_topic"


def test_assistant_intent_classifies_knowledge_questions():
    adv = assistant.FlashPilotAssistant(index=None)
    assert adv.intent("brom preloader da") == "knowledge"
    assert adv.intent("   ") == "empty"


_FLASHPILOT_TOPIC_QUESTIONS = (
    "how do I put my phone into EDL mode",
    "what is emergency download",
    "what does port 9008 mean",
    "what is QCOM",
    "what is Qualcomm",
    "what is firehose",
    "which programmer should I load",
    "how do I read device info in Odin mode",
    "how do I connect a device in download mode",
    "what is Samsung download-mode",
    "what is Spreadtrum",
    "what is UNISOC",
    "what is SPD",
    "what is BSL",
    "what is Rockchip",
    "what is RK",
    "what is RK3588",
    "what is a preloader",
    "what is a DA",
    "what is a scatter file",
    "what is a PIT file",
    "what is a PAC file",
    "what is vbmeta",
    "what is a boot image",
    "what is eMMC",
    "what is UFS",
    "what is NV data",
    "what is QCN",
    "what is IMEI",
    "what is fastboot",
    "what is modem",
)


@pytest.mark.parametrize("question", _FLASHPILOT_TOPIC_QUESTIONS)
def test_assistant_intent_recognizes_flashpilot_protocol_topics(question):
    adv = assistant.FlashPilotAssistant(index=None)
    assert adv.intent(question) == "knowledge"


@pytest.mark.parametrize("question", ("what is the weather", "write me a poem"))
def test_assistant_intent_still_rejects_non_flashpilot_topics(question):
    adv = assistant.FlashPilotAssistant(index=None)
    assert adv.intent(question) == "off_topic"


_DEVICE_STATUS_QUESTIONS = (
    "which device is connected",
    "what device is connected",
    "which phone is connected",
    "what phone is connected",
    "is a device connected",
    "is my phone connected",
    "is anything connected",
    "what is connected",
    "what's connected",
    "what is plugged in",
    "which usb device is connected",
    "what mode is my device in",
    "which mode is my phone in",
    "what device do i have",
    "what phone do i have",
    "connected devices",
    "device status",
    "check my device",
)


@pytest.mark.parametrize("question", _DEVICE_STATUS_QUESTIONS)
def test_assistant_intent_detects_current_device_status(question):
    adv = assistant.FlashPilotAssistant(index=None)
    assert adv.intent(question) == "device_status"


@pytest.mark.parametrize(
    "question",
    (
        "how do I connect a device in download mode",
        "how do I put my phone into EDL mode",
        "what is fastboot",
        "why does my device not connect",
        "how do I flash a connected device",
    ),
)
def test_assistant_intent_does_not_hijack_device_procedures(question):
    adv = assistant.FlashPilotAssistant(index=None)
    assert adv.intent(question) != "device_status"


def _probe(**updates):
    """A complete probe-shaped dict; tests override only the relevant values."""
    probe = {
        "key": "device-1",
        "transport": "adb",
        "engine": "adb",
        "model": "",
        "brand": "",
        "serial": "",
        "android": "",
        "build": "",
        "identity_source": "",
        "model_known": False,
        "detail": [],
        "error": "",
    }
    probe.update(updates)
    return probe


def test_device_status_answer_without_probes_reports_the_usb_check():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.device_status_answer([])
    assert "No device is connected right now" in answer
    assert "USB bus was checked" in answer


def test_device_status_answer_names_a_known_device_and_masks_its_serial():
    adv = assistant.FlashPilotAssistant(index=None)
    serial = "R58M12ABCDE"
    answer = adv.device_status_answer(
        [
            _probe(
                brand="Samsung",
                model="Galaxy S23",
                serial=serial,
                android="14",
                build="UP1A.231005.007",
                identity_source="adb",
                model_known=True,
            )
        ]
    )
    masked = "•" * (len(serial) - 4) + serial[-4:]
    assert "Samsung Galaxy S23" in answer
    assert "Mode: ADB" in answer
    assert masked in answer
    assert serial not in answer
    assert "Android version: 14" in answer
    assert "Build: UP1A.231005.007" in answer
    assert "Identity source: ADB" in answer


@pytest.mark.parametrize(
    ("brand", "model_name", "expected"),
    (
        ("TECNO", "TECNO SPARK 8", "TECNO SPARK 8"),
        ("tecno", "TeCnO_Spark-8", "TeCnO_Spark-8"),
        ("Samsung", "SM-A125F", "Samsung SM-A125F"),
        ("Samsung", "samsung-galaxy_S23", "samsung-galaxy_S23"),
    ),
)
def test_device_status_answer_prefixes_brand_only_when_missing(
    brand, model_name, expected
):
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.device_status_answer(
        [_probe(brand=brand, model=model_name, model_known=True)]
    )
    assert answer.startswith(f"{expected} is connected.")


def test_device_status_answer_does_not_invent_a_model_for_mode_only_probes():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.device_status_answer(
        [
            _probe(
                transport="qualcomm-edl",
                engine="qcom",
                brand="Unverified brand",
                model="Unverified model",
                model_known=False,
            )
        ]
    )
    assert "Mode: EDL" in answer
    assert "cannot be determined automatically" in answer
    assert "Read Device Info" in answer
    assert "Unverified brand" not in answer
    assert "Unverified model" not in answer


def test_device_status_answer_reports_a_short_probe_error():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.device_status_answer(
        [_probe(error="USB permission denied\nwhile opening the interface")]
    )
    assert "device check failed" in answer
    assert "USB permission denied while opening the interface" in answer
    assert "\n" not in answer


def test_device_status_answer_lists_two_devices_one_line_each():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.device_status_answer(
        [
            _probe(
                key="device-1",
                brand="Google",
                model="Pixel 8",
                serial="1234567890",
                model_known=True,
                identity_source="usb_descriptor",
            ),
            _probe(
                key="device-2",
                transport="samsung-download",
                engine="odin",
                model_known=False,
            ),
        ]
    )
    lines = answer.splitlines()
    assert lines[0] == "Device check results:"
    assert len(lines) == 3
    assert all(line.startswith("- ") for line in lines[1:])
    assert "Google Pixel 8" in lines[1]
    assert "USB descriptor" in lines[1]
    assert "Mode: Download" in lines[2]


def test_device_status_answer_uses_the_injected_translator():
    seen = []

    def translate(text):
        seen.append(text)
        return "T:" + text

    adv = assistant.FlashPilotAssistant(index=None, translate=translate)
    answer = adv.device_status_answer(
        [
            _probe(
                brand="Google",
                model="Pixel 8",
                serial="1234567890",
                android="15",
                build="AP3A.241005.015",
                identity_source="adb",
                model_known=True,
            )
        ]
    )
    assert answer.startswith("T:Google Pixel 8 is connected")
    assert assistant._DEVICE_STATUS_CONNECTED_SOURCE in seen
    assert assistant._DEVICE_STATUS_ANDROID_SOURCE in seen
    assert assistant._DEVICE_STATUS_BUILD_SOURCE in seen
    assert assistant._DEVICE_IDENTITY_SOURCE_LABELS["adb"] in seen

    seen.clear()
    assert adv.device_status_answer([]) == "T:" + assistant._DEVICE_STATUS_NONE_SOURCE
    assert seen == [assistant._DEVICE_STATUS_NONE_SOURCE]


def test_ask_uses_supplied_probes_only_for_device_status_questions():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.ask("which device is connected", probes=[])
    assert answer.complete is True
    assert answer.answer == assistant._DEVICE_STATUS_NONE_SOURCE
    assert answer.sources == []

    # With no snapshot this remains an ordinary, incomplete knowledge request.
    fallback = adv.ask("which device is connected")
    assert fallback.complete is False
    assert fallback.answer == ""

    # Supplying probes does not change a non-status question.
    other = adv.ask("what is fastboot", probes=[])
    assert other.complete is False
    assert other.answer == ""


def test_assistant_uses_history_for_follow_up_questions(tmp_path):
    ops = tmp_path / "operations"
    (ops / "frp").mkdir(parents=True)
    (ops / "frp" / "index.md").write_text(
        "# FRP\n\nUse the ADB setup wizard path after authorization.\n", encoding="utf-8"
    )
    idx = retrieval.build_combined([str(tmp_path)], None)
    adv = assistant.FlashPilotAssistant(index=idx)

    # A bare follow-up has no grounding on its own...
    bare = adv.ask("what about the bootloader?")
    assert bare.complete is False

    # ...but with the prior turn's context it resolves.
    answer = adv.ask(
        "what about the bootloader?",
        history=["adb frp setup wizard authorization"],
    )
    assert answer.complete is True
    assert "operations/frp/index.md" in answer.answer


def test_assistant_flow_chunks_are_retrievable(tmp_path):
    flows = tmp_path / "flows.rs"
    _flows_file(flows)
    idx = retrieval.build_combined([str(tmp_path)], str(flows))
    adv = assistant.FlashPilotAssistant(index=idx)
    answer = adv.ask("remove frp")
    assert answer.complete is True
    assert "src/flows.rs" in answer.answer
    assert any(s.startswith("src/") for s in answer.sources)


def test_assistant_answers_greetings_from_small_talk():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.ask("hello")
    assert answer.complete is True
    assert "FlashPilot Assistant" in answer.answer
    assert answer.sources == []


def test_assistant_answers_farewells_from_small_talk():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.ask("thanks")
    assert answer.complete is True
    assert "FlashPilot Assistant" in answer.answer


def test_assistant_answers_capability_questions():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.ask("what can you do?")
    assert answer.complete is True
    assert "flashing" in answer.answer.lower()
    assert "read-only" in answer.answer.lower()


def test_assistant_refuses_off_topic_questions():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.ask("who won the football world cup in 2022?")
    assert answer.complete is True
    assert "FlashPilot Assistant" in answer.answer
    assert "flashing" in answer.answer.lower()


def test_assistant_still_answers_real_flashpilot_questions(tmp_path):
    ops = tmp_path / "operations"
    ops.mkdir()
    (ops / "frp" / "index.md").parent.mkdir(parents=True, exist_ok=True)
    (ops / "frp" / "index.md").write_text(
        "# FRP\n\nUse the ADB setup wizard path after authorization.\n", encoding="utf-8"
    )
    idx = retrieval.build_combined([str(tmp_path)], None)
    adv = assistant.FlashPilotAssistant(index=idx)
    answer = adv.ask("how do I remove FRP with ADB?")
    assert answer.complete is True
    assert "[operations/frp/index.md" in answer.answer


# ----------------------------------------------------------------------
# Canned small-talk answers + translation hook
# ----------------------------------------------------------------------

_SMALL_TALK_CASES = (
    ("hello", "greeting"),
    ("thanks", "farewell"),
    ("what can you do?", "capability"),
    ("who won the football world cup in 2022?", "off_topic"),
)


def test_canned_small_talk_answers_are_unchanged_without_translate():
    adv = assistant.FlashPilotAssistant(index=None)
    assert adv.translate is None
    for question, intent in _SMALL_TALK_CASES:
        answer = adv.ask(question)
        assert answer.complete is True
        assert answer.answer == assistant._ANSWERS[intent]
        assert answer.sources == []


def test_canned_small_talk_answers_are_translated_when_translate_is_set():
    seen = []

    def translate(text):
        seen.append(text)
        return "T:" + text

    adv = assistant.FlashPilotAssistant(index=None, translate=translate)
    expected = {assistant._ANSWERS[intent] for _question, intent in _SMALL_TALK_CASES}
    for question, intent in _SMALL_TALK_CASES:
        answer = adv.ask(question)
        assert answer.answer == "T:" + assistant._ANSWERS[intent]
    assert set(seen) == expected


def test_identity_translate_passthrough_records_every_canned_answer():
    seen = []
    adv = assistant.FlashPilotAssistant(
        index=None, translate=lambda text: (seen.append(text), text)[1]
    )
    for question, intent in _SMALL_TALK_CASES:
        answer = adv.ask(question)
        assert answer.answer == assistant._ANSWERS[intent]
    assert set(seen) == {assistant._ANSWERS[intent] for _q, intent in _SMALL_TALK_CASES}


def test_command_correction_is_translated_when_translate_is_set(tmp_path):
    flows = tmp_path / "flows.rs"
    flows.write_text(
        'flow!("adb_frp", "ADB FRP clear", "Remove FRP", "ADB")\n',
        encoding="utf-8",
    )
    idx = retrieval.build_combined([str(tmp_path)], str(flows))
    adv = assistant.FlashPilotAssistant(
        index=idx,
        flows=[{"key": "adb_frp", "label": "ADB FRP clear", "job": "Remove FRP", "mode": "ADB"}],
        translate=lambda text: "T:" + text,
    )
    answer = adv.ask("what does frp_adb do?")
    assert answer.corrections
    assert all(c.startswith("T:Command correction: `frp_adb`") for c in answer.corrections)
    assert any("adb_frp" in c for c in answer.corrections)


def test_device_context_fragments_are_translated():
    seen = []

    def translate(text):
        seen.append(text)
        return "T:" + text

    adv = assistant.FlashPilotAssistant(index=None, translate=translate)
    device = {"adb": "connected", "model": "SM-S911B"}
    text = adv._device_context(device)
    assert text == "T:Device context: T:ADB status: connected · T:Model: SM-S911B"
    assert "Device context: " in seen
    assert "ADB status: " in seen
    assert "Model: " in seen


def _assistant_source_strings():
    """Every English source string the assistant can hand to the translator."""
    sources = [
        assistant._GREETING_ANSWER,
        assistant._FAREWELL_ANSWER,
        assistant._CAPABILITY_ANSWER,
        assistant._OFF_TOPIC_ANSWER,
        assistant._COMMAND_CORRECTION_SOURCE,
        assistant._DEVICE_CONTEXT_PREFIX,
    ]
    sources.extend(assistant._DEVICE_CONTEXT_PART_SOURCES.values())
    sources.extend(assistant._DEVICE_IDENTITY_SOURCE_LABELS.values())
    sources.extend(
        [
            assistant._DEVICE_STATUS_NONE_SOURCE,
            assistant._DEVICE_STATUS_CONNECTED_SOURCE,
            assistant._DEVICE_STATUS_MODEL_UNKNOWN_SOURCE,
            assistant._DEVICE_STATUS_PROBE_ERROR_SOURCE,
            assistant._DEVICE_STATUS_MULTI_SOURCE,
            assistant._DEVICE_STATUS_ANDROID_SOURCE,
            assistant._DEVICE_STATUS_BUILD_SOURCE,
            assistant._DIAGNOSE_NO_TAIL_SOURCE,
            assistant._DIAGNOSE_NO_PATTERN_SOURCE,
            assistant._FLASH_GUIDE_NO_DEVICE_SOURCE,
            assistant._FLASH_GUIDE_ADB_SOURCE,
            assistant._FLASH_GUIDE_MODE_SOURCE,
            assistant._FLASH_GUIDE_NO_FLOWS_SOURCE,
            assistant._LANGUAGE_CHANGED_SOURCE,
            assistant._LANGUAGE_UNSUPPORTED_SOURCE,
            assistant._LANGUAGE_SUPPORTED_LIST_SOURCE,
            assistant._QUIT_CONFIRM_SOURCE,
            assistant._QUIT_BLOCKED_SOURCE,
            assistant._ERROR_WHY_SOURCE,
            assistant._ERROR_FIX_SOURCE,
            assistant._ERROR_RISK_SOURCE,
            assistant._ERROR_MATCHED_SOURCE,
            assistant._CHUNK_FRAME_SOURCE,
            assistant._CONSOLE_FRAME_SOURCE,
        ]
    )
    return sources


def test_new_assistant_source_strings_are_catalog_keys_with_parity():
    root = Path(__file__).resolve().parents[1] / "i18n" / "json"
    english = json.loads((root / "en.json").read_text(encoding="utf-8"))
    for source in _assistant_source_strings():
        assert source in english["strings"], source
        for path in sorted(root.glob("*.json")):
            data = json.loads(path.read_text(encoding="utf-8"))
            assert set(data["strings"]) == set(english["strings"]), path
            assert source in data["strings"], (path, source)


# -- diagnose / flash-guide intents ----------------------------------------


@pytest.mark.parametrize(
    "question",
    (
        "Explain exactly why the last operation failed, using the console tail "
        "and the selected device.",
        "why did the last operation fail?",
        "diagnose my phone",
        "what went wrong with the adb flow?",
    ),
)
def test_intent_routes_troubleshooting_prompts_to_diagnose(question):
    adv = assistant.FlashPilotAssistant(index=None)
    assert adv.intent(question) == "diagnose"


def test_diagnose_without_a_tail_is_honest_and_complete():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.ask(
        "Explain exactly why the last operation failed.",
        device={"adb": "device", "model": "TECNO KG6", "mode": "ADB"},
        log_tail="",
    )
    assert answer.complete is True
    assert "Model: TECNO KG6" in answer.answer
    assert assistant._DIAGNOSE_NO_TAIL_SOURCE in answer.answer
    assert "I don't have knowledge" not in answer.answer


def test_diagnose_without_a_known_pattern_shows_the_recent_tail():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.ask(
        "why did the last operation fail?",
        log_tail="INFO detect ok\nINFO waiting for device\nWARN something odd",
    )
    assert answer.complete is True
    assert "WARN something odd" in answer.answer
    assert "[console ·" not in answer.answer


@pytest.mark.parametrize(
    "question",
    (
        "how to flash this device",
        "how do I flash my phone?",
        "how do I install firmware on this device",
        "reflash the stock rom",
    ),
)
def test_intent_routes_flash_howto_to_flash_guide(question):
    adv = assistant.FlashPilotAssistant(index=None)
    assert adv.intent(question) == "flash_guide"


def test_flash_guide_names_the_mode_and_real_flash_flows():
    flows = [
        {"key": "odin_flash_tar", "label": "Flash firmware tar (native)",
         "job": "Flash Firmware", "mode": "ADB"},
        {"key": "frp_adb", "label": "Remove FRP", "job": "Remove FRP", "mode": "ADB"},
    ]
    adv = assistant.FlashPilotAssistant(index=None, flows=flows)
    answer = adv.ask(
        "how to flash this device",
        device={"model": "TECNO KG6", "mode": "ADB"},
        flows=flows,
    )
    assert answer.complete is True
    assert "TECNO KG6" in answer.answer
    assert "ADB mode" in answer.answer
    assert "odin_flash_tar" in answer.answer
    assert "frp_adb" not in answer.answer


def test_flash_guide_in_download_mode_points_at_the_matching_flow_mode():
    flows = [
        {"key": "odin_flash_tar", "label": "Flash firmware tar",
         "job": "Flash Firmware", "mode": "Download"},
    ]
    adv = assistant.FlashPilotAssistant(index=None, flows=flows)
    answer = adv.ask(
        "how do I flash my phone?",
        device={"model": "SM-A125F", "mode": "Download"},
        flows=flows,
    )
    assert "Download mode" in answer.answer
    assert "odin_flash_tar" in answer.answer


def test_flash_guide_without_flows_is_still_useful():
    adv = assistant.FlashPilotAssistant(index=None, flows=[])
    answer = adv.ask("how to flash this device", device=None, flows=[])
    assert answer.complete is True
    assert assistant._FLASH_GUIDE_NO_DEVICE_SOURCE in answer.answer
    assert assistant._FLASH_GUIDE_NO_FLOWS_SOURCE in answer.answer


def test_help_me_diagnose_is_not_swallowed_by_capability():
    adv = assistant.FlashPilotAssistant(index=None)
    assert adv.intent("help me diagnose my phone") == "diagnose"
    assert adv.intent("help") == "capability"
    assert adv.intent("help me") == "capability"


def test_retrieval_skips_localized_copies_and_docs(tmp_path):
    ops = tmp_path / "operations"
    _write = lambda rel, text: (
        (ops / rel).parent.mkdir(parents=True, exist_ok=True),
        (ops / rel).write_text(text, encoding="utf-8"),
    )
    _write("frp/index.md", "## EDL\n\nEnglish EDL notes.\n")
    _write("ar/frp/index.md", "## EDL\n\nملاحظات EDL مترجمة.\n")
    _write("frp/other.md", "## EDL\n\nMore English notes.\n")
    idx = retrieval.build_from_root(str(ops))
    assert idx is not None
    paths = {chunk.path for chunk in idx.chunks}
    assert "frp/index.md" in paths
    assert "ar/frp/index.md" not in paths


def test_default_corpus_does_not_index_docs_translations():
    roots = retrieval.candidate_roots()
    assert all(not root.rstrip("/").endswith("docs") for root in roots)


# -- language and quit control commands ------------------------------------


@pytest.mark.parametrize(
    ("question", "code"),
    (
        ("change language to Arabic", "ar"),
        ("switch to French", "fr"),
        ("answer in Türkçe", "tr"),
        ("please reply in 日本語", "ja"),
        ("set the app language to Chinese", "zh"),
        ("language: Español", "es"),
        ("use Portuguese", "pt"),
        ("write in हिन्दी", "hi"),
    ),
)
def test_intent_routes_language_commands_and_resolves_aliases(question, code):
    adv = assistant.FlashPilotAssistant(index=None)
    assert adv.intent(question) == "language"
    answer = adv.ask(question)
    assert answer.complete is True
    assert answer.action == {
        "type": "set_language",
        "language": code,
        "language_name": assistant.languages.language_for(code).name,
    }


def test_language_command_answer_is_translated_and_lists_unsupported():
    adv = assistant.FlashPilotAssistant(
        index=None, translate=lambda text: "T:" + text
    )
    changed = adv.ask("change language to Arabic")
    assert changed.answer == "T:" + assistant._LANGUAGE_CHANGED_SOURCE.format(
        language="العربية"
    )
    unsupported = adv.ask("change language to Klingon")
    assert unsupported.complete is True
    assert unsupported.action is None
    assert "Klingon" in unsupported.answer
    assert unsupported.answer.startswith("T:")
    assert "Supported languages" in unsupported.answer
    listing = adv.ask("which languages do you support?")
    assert listing.action is None
    assert "English" in listing.answer and "Türkçe" in listing.answer


def test_ordinary_questions_mentioning_languages_are_not_commands():
    adv = assistant.FlashPilotAssistant(index=None)
    for question in (
        "how do I change the language of my phone?",
        "change to download mode",
        "use odin to flash",
        "close the console dock",
    ):
        assert adv.intent(question) not in ("language", "quit")
        assert assistant.languages.parse_control_command(question) is None


@pytest.mark.parametrize(
    "question",
    (
        "quit",
        "quit the app",
        "exit flashpilot",
        "close the application",
        "please quit",
        "quit now",
        "fermer l'application",
    ),
)
def test_quit_command_parses_and_returns_action(question):
    adv = assistant.FlashPilotAssistant(index=None)
    assert adv.intent(question) == "quit"
    answer = adv.ask(question)
    assert answer.complete is True
    assert answer.action == {"type": "quit"}
    assert answer.answer == assistant._QUIT_CONFIRM_SOURCE


def test_quit_command_is_blocked_while_a_flow_is_running():
    adv = assistant.FlashPilotAssistant(index=None)
    answer = adv.ask("quit the app", allow_quit=False)
    assert answer.complete is True
    assert answer.action is None
    assert answer.answer == assistant._QUIT_BLOCKED_SOURCE


def test_supported_language_table_matches_the_i18n_manifest():
    import json
    from pathlib import Path

    manifest = json.loads(
        (Path(__file__).resolve().parents[1] / "i18n" / "manifest.json").read_text(
            encoding="utf-8"
        )
    )
    expected = [(row["code"], row["name"]) for row in manifest["ui"]]
    assert [(lang.code, lang.name) for lang in assistant.languages.LANGUAGES] == expected


@pytest.mark.parametrize(
    ("question", "code"),
    (
        ("change la langue en arabe", "ar"),
        ("cambia el idioma a árabe", "ar"),
        ("ändere die Sprache auf deutsch", "de"),
        ("mude o idioma para português", "pt"),
        ("измени язык на русский", "ru"),
        ("把语言改成阿拉伯语", "ar"),
        ("言語を日本語に変更", "ja"),
        ("غير اللغة إلى العربية", "ar"),
        ("भाषा हिन्दी में बदलें", "hi"),
        ("dili türkçe yap", "tr"),
    ),
)
def test_localised_language_commands_resolve(question, code):
    command = assistant.languages.parse_control_command(question)
    assert command is not None
    assert command.kind == "language"
    assert command.value == code


def test_localised_phone_language_question_is_not_a_command():
    for question in (
        "comment changer la langue de mon téléphone",
        "cómo cambio el idioma de mi teléfono",
        "wie ändere ich die Sprache meines Telefons",
        "как изменить язык телефона",
        "passe en mode download",
    ):
        assert assistant.languages.parse_control_command(question) is None

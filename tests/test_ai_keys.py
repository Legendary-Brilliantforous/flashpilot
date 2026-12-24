"""Keyring-only API-key storage: no plaintext fallback, ever."""

from __future__ import annotations

import pytest

from python.core.ai import keys


class _StubKeyring:
    def __init__(self):
        self.store: dict[tuple[str, str], str] = {}

    def get_password(self, service, username):
        return self.store.get((service, username))

    def set_password(self, service, username, value):
        self.store[(service, username)] = value

    def delete_password(self, service, username):
        if (service, username) not in self.store:
            raise keys.KeyringError("not found")
        del self.store[(service, username)]


class _StubBackend:
    pass


@pytest.fixture()
def stub_keyring(monkeypatch):
    stub = _StubKeyring()
    monkeypatch.setattr(keys, "keyring", stub)
    monkeypatch.setattr(
        keys, "KeyringError", type("KeyringError", (Exception,), {})
    )
    monkeypatch.setattr(keys, "_backend", lambda: _StubBackend())
    return stub


def test_roundtrip_store_get_delete(stub_keyring):
    assert keys.available()[0] is True
    assert keys.get_key("openai") is None
    keys.set_key("openai", "sk-secret")
    assert keys.get_key("openai") == "sk-secret"
    assert stub_keyring.store[(keys.SERVICE, "openai")] == "sk-secret"
    keys.delete_key("openai")
    assert keys.get_key("openai") is None


def test_missing_package_disables_storage(monkeypatch):
    monkeypatch.setattr(keys, "keyring", None)
    usable, reason = keys.available()
    assert usable is False
    assert "keyring" in reason
    with pytest.raises(RuntimeError):
        keys.set_key("openai", "sk-secret")
    assert keys.get_key("openai") is None


def test_fail_backend_counts_as_unavailable(monkeypatch):
    class Keyring:  # name matches the keyring fail backend convention
        pass

    Keyring.__module__ = "keyring.backends.fail"
    monkeypatch.setattr(keys, "keyring", object())
    monkeypatch.setattr(keys, "_backend", lambda: Keyring())
    usable, reason = keys.available()
    assert usable is False
    assert "Secret Service" in reason


def test_mask_key_never_reveals_the_secret():
    masked = keys.mask_key("sk-proj-abcdefgh12345678")
    assert masked.startswith("sk-")
    assert masked.endswith("5678")
    assert "abcdefgh" not in masked
    assert keys.mask_key("") == ""
    assert set(keys.mask_key("short")) == {"•"}


def test_deb_packaging_preserves_keyring_backend_metadata():
    """The .deb must keep .dist-info for keyring/SecretStorage.

    keyring discovers SecretService through importlib.metadata entry points
    stored in .dist-info/entry_points.txt. Stripping every dist-info made the
    installed advisor report "no Secret Service backend" on a working desktop
    and left the send button disabled.
    """
    from pathlib import Path

    script = (
        Path(__file__).resolve().parent.parent / "packaging" / "build-deb.sh"
    ).read_text()
    assert 'rm -rf "$SP"/*.dist-info' not in script
    assert 'md.entry_points(group="keyring.backends")' in script
    assert "keyring" in (
        Path(__file__).resolve().parent.parent / "requirements.txt"
    ).read_text()

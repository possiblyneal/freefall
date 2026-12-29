"""Exercise doctor through the real Gemini adapter without sending requests."""

from unittest.mock import AsyncMock

import pytest

from freefall import cli
from freefall.config import Config
from freefall.providers import gemini
from freefall.providers.base import ProviderError


@pytest.fixture
def doctor(monkeypatch, capsys):
    cfg = Config(
        provider="gemini:selected",
        decider="local",
        key_envs={"gemini": ["TEST_GEMINI_KEY"], "vercel": ["TEST_GATEWAY_KEY"]},
    )
    monkeypatch.delenv("TEST_GATEWAY_KEY", raising=False)
    monkeypatch.setenv("TEST_GEMINI_KEY", "fixture")
    monkeypatch.setattr(cli, "_config_from_args", lambda args: cfg)
    monkeypatch.setattr(cli, "_perm_checks", lambda: [])
    monkeypatch.setattr(cli, "_local_servers", AsyncMock(return_value=[]))
    monkeypatch.setattr(cli, "brain_status", AsyncMock(return_value="running"))
    monkeypatch.setattr(cli, "app_selection", lambda: (None, None))
    for check in ("pointer_check", "voice_check", "chatgpt_plan_check"):
        monkeypatch.setattr(cli, check, lambda cfg: ("ok", None))

    from freefall.capture import displays

    monkeypatch.setattr(displays, "list_displays", lambda: [])
    monkeypatch.setattr(displays, "cursor_position", lambda: (0, 0))

    def run(*args, parts=None, provider="gemini:selected", fail=False):
        cfg.provider = provider
        calls = []

        async def stream(url, **kwargs):
            calls.append(url.split("/models/")[-1].split(":")[0])
            if fail:
                raise ProviderError("model unavailable")
            yield {"candidates": [{"content": {"parts": parts if parts is not None else [{"text": "ok"}]}}]}

        monkeypatch.setattr(gemini, "sse_json", stream)
        assert cli.main(["doctor", *args]) == 0
        return calls, capsys.readouterr().out

    return run


@pytest.mark.parametrize("provider", ["gemini:selected", "google:selected"])
def test_ping_uses_configured_model_even_with_alias(doctor, provider):
    calls, output = doctor("--ping", provider=provider)
    assert calls == ["selected"]
    assert "All good" in output


@pytest.mark.parametrize("parts", [[], [{"text": "  "}], [{"thought": True, "text": "internal"}]])
def test_empty_or_thought_only_reply_is_not_a_success(doctor, parts):
    _, output = doctor("--ping", parts=parts)
    # The adapter may raise its own empty-reply error instead (Gemini does when
    # nothing came back); either way the ping must fail and reach the summary.
    assert "  gemini:selected" in output and "FAIL" in output
    assert "To fix" in output and "All good" not in output


def test_explicit_pings_replace_defaults_and_failures_reach_summary(doctor):
    calls, output = doctor("--ping", "--ping-spec", "gemini:first", "--ping-spec", "google:second", fail=True)
    assert calls == ["first", "second"]
    assert "model unavailable" in output
    assert "To fix" in output and "All good" not in output


def test_plain_doctor_does_not_ping(doctor):
    assert doctor()[0] == []


def test_selected_gateway_failure_reaches_summary(doctor, monkeypatch):
    monkeypatch.delenv("TEST_GEMINI_KEY")
    monkeypatch.setenv("TEST_GATEWAY_KEY", "fixture")
    ping = AsyncMock(return_value=(False, "model unavailable"))
    monkeypatch.setattr(cli, "_ping", ping)
    spec = "vercel:google/selected"
    _, output = doctor("--ping", provider=spec)
    ping.assert_awaited_once()
    assert ping.await_args.args[0] == spec
    assert "model unavailable" in output and "All good" not in output


def test_gateway_needs_both_selection_and_key(monkeypatch):
    cfg = Config(provider="vercel:google/selected", key_envs={"vercel": ["TEST_GATEWAY_KEY"]})
    monkeypatch.delenv("TEST_GATEWAY_KEY", raising=False)
    assert cli._ping_specs(cfg) == []
    monkeypatch.setenv("TEST_GATEWAY_KEY", "fixture")
    cfg.provider = "ollama:local"
    assert cli._ping_specs(cfg) == []


def test_shared_key_does_not_turn_a_text_ping_into_a_live_session(monkeypatch):
    cfg = Config(provider="gemini-live:voice", key_envs={"gemini": ["TEST_GEMINI_KEY"]})
    monkeypatch.setenv("TEST_GEMINI_KEY", "fixture")
    assert cli._ping_specs(cfg) == [cli.DEFAULT_PING_MODELS["gemini"]]


def test_only_selected_adapter_replaces_its_default(monkeypatch):
    cfg = Config(provider="claude:chosen", key_envs={"anthropic": ["TEST_A"], "gemini": ["TEST_G"]})
    monkeypatch.setenv("TEST_A", "fixture")
    monkeypatch.setenv("TEST_G", "fixture")
    assert cli._ping_specs(cfg) == ["claude:chosen", cli.DEFAULT_PING_MODELS["gemini"]]
    monkeypatch.delenv("TEST_A")
    assert cli._ping_specs(cfg) == [cli.DEFAULT_PING_MODELS["gemini"]]


def test_ping_spec_requires_explicit_opt_in(doctor):
    calls, output = doctor("--ping-spec", "gemini:selected")
    assert calls == []
    assert "--ping-spec requires --ping" in output and "All good" not in output


def test_no_eligible_models_reports_a_skipped_ping(doctor, monkeypatch):
    monkeypatch.delenv("TEST_GEMINI_KEY")
    calls, output = doctor("--ping")
    assert calls == []
    assert "No eligible" in output and "All good" not in output


def test_a_different_model_reply_does_not_verify_the_selected_model(doctor):
    calls, output = doctor("--ping", "--ping-spec", "gemini:other")
    assert calls == ["other"]
    assert "gemini:other" in output and "ok  first token" in output
    assert "gemini:selected was not pinged" in output and "All good" not in output


def test_selected_model_reply_counts_with_an_equivalent_alias(doctor):
    calls, output = doctor("--ping", "--ping-spec", "google:selected")
    assert calls == ["selected"]
    assert "All good" in output


def test_same_model_on_another_server_does_not_verify_selection(doctor, monkeypatch):
    ping = AsyncMock(return_value=(True, "ok  first token"))
    monkeypatch.setattr(cli, "_ping", ping)
    _, output = doctor("--ping", "--ping-spec", "lmstudio:local", provider="ollama:local")
    assert ping.await_args.args[0] == "lmstudio:local"
    assert "ollama:local was not pinged" in output and "All good" not in output

"""Budget and stream checks for OpenAI-compatible thinking models."""

import pytest

from freefall.providers.openai_compatible import OpenAICompatibleProvider, output_budget


@pytest.mark.parametrize(
    "model",
    ["qwen4-3bit-vision", "Qwen/Qwen3.5:7b", "glm-5.3-flash", "deepseek-r1:7b", "my-thinking-model", "claude-opus-4"],
)
def test_hidden_reasoning_leaves_room_for_the_answer(model):
    provider = OpenAICompatibleProvider(model, None, "https://example.invalid")
    assert provider.payload([], [], 600)["max_tokens"] == 2648
    assert output_budget(model, 32000) == 32768
    assert output_budget(model, 40000) == 40000


@pytest.mark.parametrize("model", ["qwen2.5-vl", "qwen30", "glm-3-turbo", "llama3", "overthinking"])
def test_other_model_budgets_are_unchanged(model):
    assert output_budget(model, 600) == 600


def test_ollama_thinking_switch_and_hosted_provider_budgets():
    from freefall.providers.deepseek import DeepSeekProvider
    from freefall.providers.openrouter import OpenRouterProvider

    url = "https://example.invalid"
    off = OpenAICompatibleProvider("qwen4-3bit-vision", None, url, vendor="ollama", think_off=True)
    on = OpenAICompatibleProvider("qwen4-3bit-vision", None, url, vendor="ollama")
    assert off.payload([], [], 600)["max_tokens"] == 600
    assert on.payload([], [], 600)["max_tokens"] == 2648
    none = OpenAICompatibleProvider("qwen4", None, url, reasoning_effort="none")
    assert none.payload([], [], 600)["max_tokens"] == 600
    router = OpenRouterProvider("qwen/qwen3-vl-8b", None, url)
    assert router.payload([], [], 600)["max_tokens"] == 600
    router.reasoning_required = True
    assert router.payload([], [], 600)["max_tokens"] == 2648
    assert DeepSeekProvider("deepseek-r1", None, url).payload([], [], 600)["max_tokens"] == 600

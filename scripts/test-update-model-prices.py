"""Offline checks for scripts/update-model-prices (no network)."""

import json
import runpy
import unittest
from pathlib import Path

generator = runpy.run_path(str(Path(__file__).with_name("update-model-prices")))

SOURCE = {
    "sample_spec": {"note": "ignored"},
    "claude-opus-5-5": {
        "litellm_provider": "anthropic", "mode": "chat",
        "input_cost_per_token": 4e-06, "output_cost_per_token": 2e-05,
        "cache_read_input_token_cost": 2e-07, "cache_creation_input_token_cost": 5e-06,
        "input_cost_per_token_batches": 2e-06, "max_input_tokens": 200000,
    },
    "claude-opus-5-5-20261001": {
        "litellm_provider": "anthropic", "mode": "chat", "max_input_tokens": 200000,
        "input_cost_per_token": 4e-06, "output_cost_per_token": 2e-05,
        "cache_read_input_token_cost": 2e-07, "cache_creation_input_token_cost": 5e-06,
    },
    "gpt-6.2-astra": {
        "litellm_provider": "openai", "mode": "chat",
        "input_cost_per_token": 8e-06, "output_cost_per_token": 4e-05,
        "cache_read_input_token_cost": 4e-07,
        "input_cost_per_token_above_272k_tokens": 1.6e-05,
        "output_cost_per_token_above_272k_tokens": 6e-05,
        "input_cost_per_token_above_272k_tokens_priority": 3.2e-05,
    },
    "moonshot/kimi-k3.1-pro": {
        "litellm_provider": "moonshot", "mode": "chat",
        "input_cost_per_token": 2e-06, "output_cost_per_token": 1e-05,
    },
    "azure/gpt-6.2-astra": {"litellm_provider": "azure", "mode": "chat", "input_cost_per_token": 9e-06, "output_cost_per_token": 1e-05},
    "dall-e-9": {"litellm_provider": "openai", "mode": "image_generation", "input_cost_per_token": 1e-06, "output_cost_per_token": 1e-06},
}
ALIASES = {"aliases": {"claude-opus-5-5": ["opus"], "kimi-k3.1-pro": ["k3.1-pro"]}, "families": [{"prefix": "jev", "model": "jev", "exact": True}]}
SEED = {"models": [
    {"provider": "anthropic", "model": "claude-opus-5-5", "input": 99, "output": 99, "cache_read": None, "cache_write": None},
    {"provider": "typesafe", "model": "jev", "input": 0.042, "output": None, "cache_read": None, "cache_write": None},
]}


class GeneratorTest(unittest.TestCase):
    def setUp(self):
        self.table = generator["build"](SOURCE, ALIASES, SEED, "2026-12-01", "abc123")
        self.models = {m["model"]: m for m in self.table["models"]}

    def test_first_party_chat_models_only(self):
        self.assertEqual(set(self.models), {"claude-opus-5-5", "gpt-6.2-astra", "kimi-k3.1-pro", "jev"})

    def test_per_million_prices_tiers_and_aliases(self):
        opus = self.models["claude-opus-5-5"]
        self.assertEqual((opus["input"], opus["output"], opus["cache_read"], opus["cache_write"]), (4.0, 20.0, 0.2, 5.0))
        self.assertEqual(opus["aliases"], ["opus"])
        astra = self.models["gpt-6.2-astra"]
        self.assertIsNone(astra["cache_write"])
        self.assertEqual(astra["tiers"], [{"above_prompt_tokens": 272000, "input": 16.0, "output": 60.0, "cache_read": None, "cache_write": None}])
        self.assertEqual(self.models["kimi-k3.1-pro"]["aliases"], ["k3.1-pro"])

    def test_context_window_is_kept_when_the_source_has_one(self):
        self.assertEqual(self.models["claude-opus-5-5"]["context_tokens"], 200000)
        self.assertNotIn("context_tokens", self.models["gpt-6.2-astra"])

    def test_seed_only_fills_gaps_and_version_is_the_snapshot(self):
        self.assertEqual(self.models["claude-opus-5-5"]["input"], 4.0, "the source wins over a seed")
        self.assertEqual(self.models["jev"]["source"], "seed")
        self.assertEqual(self.table["seeded"], ["jev"])
        self.assertEqual(self.table["version"], "2026-12-01")
        self.assertEqual(self.table["source"]["licence"], "MIT")

    def test_rendered_table_is_valid_json(self):
        rendered = json.loads(generator["render"](self.table))
        self.assertEqual(len(rendered["models"]), 4)
        self.assertEqual(rendered["families"], ALIASES["families"])


if __name__ == "__main__":
    unittest.main()

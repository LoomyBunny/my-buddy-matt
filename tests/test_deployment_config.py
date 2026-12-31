#!/usr/bin/env python3
from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[1]


class DeploymentConfigTest(unittest.TestCase):
    def test_compose_forwards_every_mix_weight_with_merged_defaults(self):
        compose = (ROOT / "docker-compose.yml").read_text()
        expected = {
            "MIX_SIZE": "25",
            "MIX_GENRE_WEIGHT": "0.45",
            "MIX_HISTORY_WEIGHT": "0.35",
            "MIX_SONIC_WEIGHT": "0.15",
            "MIX_EMBEDDING_WEIGHT": "0.0",
            "MIX_SUMMARY_WEIGHT": "0.0",
            "MIX_SUMMARY_MFCC_WEIGHT": "0.25",
            "MIX_SUMMARY_CHROMA_WEIGHT": "0.25",
            "MIX_SUMMARY_SPECTRAL_WEIGHT": "0.25",
            "MIX_SUMMARY_RHYTHM_WEIGHT": "0.25",
            "MIX_DIVERSITY_WEIGHT": "0.05",
        }
        for name, default in expected.items():
            with self.subTest(name=name):
                self.assertIn(f"{name}: ${{{name}:-{default}}}", compose)

    def test_compose_mounts_essentia_runtime_read_only(self):
        compose = (ROOT / "docker-compose.yml").read_text()
        self.assertIn(":/opt/essentia:ro", compose)


if __name__ == "__main__":
    unittest.main()

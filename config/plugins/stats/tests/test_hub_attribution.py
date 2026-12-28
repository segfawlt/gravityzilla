import importlib.machinery
import importlib.util
import json
import os
import tempfile
import unittest
from pathlib import Path


def _load_agy_stats():
    script_path = Path(__file__).resolve().parent.parent / "bin" / "agy-stats"
    loader = importlib.machinery.SourceFileLoader("agy_stats_mod", str(script_path))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class TestHubAttribution(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.mod = _load_agy_stats()

    def test_hub_precedence_over_acp_and_cli_fallback(self):
        cid_hub_and_acp = "11111111-1111-1111-1111-111111111111"
        cid_acp_only = "22222222-2222-2222-2222-222222222222"
        cid_cli_only = "33333333-3333-3333-3333-333333333333"
        acp_cids = {cid_hub_and_acp.lower(), cid_acp_only.lower()}

        with tempfile.TemporaryDirectory() as tmp:
            meta_file = os.path.join(tmp, "sessions-meta.json")
            payload = {
                "version": 2,
                "next_id": 3,
                "sessions": [
                    {
                        "id": "sess-1",
                        "title": "Hub Task",
                        "cwd": "/repo/gravityzilla",
                        "repo_group": "gravityzilla",
                        "acp_session_id": cid_hub_and_acp.upper(),
                        "triage": {"cluster": "layer4"},
                    },
                    {
                        "summary": {
                            "id": "sess-2",
                            "title": "Nested Shape",
                            "cwd": "/repo/nested",
                            "repo_group": "nested",
                            "acp_session_id": "44444444-4444-4444-4444-444444444444",
                            "triage": {"cluster": "auth"},
                        }
                    },
                ],
            }
            with open(meta_file, "w", encoding="utf-8") as f:
                json.dump(payload, f)

            hub_sessions = self.mod._load_hub_sessions_by_acp_cid(state_dir=tmp)
            self.assertEqual(hub_sessions[cid_hub_and_acp]["hub_session_id"], "sess-1")
            self.assertEqual(hub_sessions[cid_hub_and_acp]["cluster"], "layer4")
            self.assertEqual(
                hub_sessions["44444444-4444-4444-4444-444444444444"]["hub_session_id"],
                "sess-2",
            )
            self.assertEqual(
                hub_sessions["44444444-4444-4444-4444-444444444444"]["cluster"],
                "auth",
            )

            self.assertEqual(
                self.mod._resolve_session_surface(
                    cid_hub_and_acp, "/home/u/.gemini/antigravity-cli", {}, None, acp_cids, hub_sessions
                ),
                "Hub",
            )
            self.assertEqual(
                self.mod._resolve_session_surface(
                    cid_acp_only, "/home/u/.gemini/antigravity-cli", {}, None, acp_cids, hub_sessions
                ),
                "ACP",
            )
            self.assertEqual(
                self.mod._resolve_session_surface(
                    cid_cli_only, "/home/u/.gemini/antigravity-cli", {}, None, acp_cids, hub_sessions
                ),
                "CLI",
            )

            title, ws = self.mod._apply_hub_session_fallbacks(
                "Untitled Session", "", hub_sessions[cid_hub_and_acp]
            )
            self.assertEqual(title, "Hub Task")
            self.assertEqual(ws, "/repo/gravityzilla")

            kept_title, kept_ws = self.mod._apply_hub_session_fallbacks(
                "Original Title", "/orig/ws", hub_sessions[cid_hub_and_acp]
            )
            self.assertEqual(kept_title, "Original Title")
            self.assertEqual(kept_ws, "/orig/ws")

    def test_corrupt_or_missing_sessions_meta_returns_empty_dict(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.assertEqual(self.mod._load_hub_sessions_by_acp_cid(state_dir=tmp), {})
            meta_file = os.path.join(tmp, "sessions-meta.json")
            with open(meta_file, "w", encoding="utf-8") as f:
                f.write("{not valid json")
            self.assertEqual(self.mod._load_hub_sessions_by_acp_cid(state_dir=tmp), {})


if __name__ == "__main__":
    unittest.main()

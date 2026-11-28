from __future__ import annotations

import io
import json
import unittest
from urllib.error import HTTPError

from nyx_llm.discovery import DiscoveryError, NyxID, Service


class Response:
    def __init__(self, payload):
        self.payload = json.dumps(payload).encode()

    def __enter__(self):
        return self

    def __exit__(self, *args):
        return False

    def read(self, limit=-1):
        return self.payload


class Opener:
    def __init__(self, responses):
        self.responses = iter(responses)
        self.requests = []

    def open(self, request, timeout):
        self.requests.append(request)
        response = next(self.responses)
        if isinstance(response, Exception):
            raise response
        return Response(response)


class DiscoveryTests(unittest.TestCase):
    def test_services_filter_by_tool_and_health_and_use_id_proxy(self):
        opener = Opener(
            [
                {
                    "keys": [
                        {
                            "id": "openai-1", "name": "OpenAI Responses", "catalog_service_slug": "llm-openai",
                            "proxy_url": "https://nyx.example/api/v1/proxy/openai-1/{path}",
                            "connected": True, "is_active": True,
                            "inference": {"wire_protocol": "openai_responses", "model_list": True},
                        },
                        {
                            "id": "openai-old", "catalog_service_slug": "llm-openai", "proxy_url": "https://nyx.example/api/v1/proxy/openai-old/{path}",
                            "connected": True, "is_active": False,
                            "inference": {"wire_protocol": "openai_responses", "model_list": True},
                        },
                        {
                            "id": "claude-1", "catalog_service_slug": "llm-anthropic", "proxy_url": "https://nyx.example/api/v1/proxy/claude-1/{path}",
                            "connected": True, "is_active": True,
                            "inference": {"wire_protocol": "anthropic_messages", "model_list": False},
                        },
                    ]
                }
            ]
        )
        client = NyxID(base_url="https://nyx.example", token="secret", opener_factory=lambda: opener)
        services = client.services("codex")
        self.assertEqual(services, [Service("openai-1", "OpenAI Responses", "https://nyx.example/api/v1/proxy/openai-1", True, "codex", "openai_responses", "llm-openai")])
        self.assertEqual(opener.requests[0].get_header("Authorization"), "Bearer secret")

    def test_agy_matches_gemini_catalog_and_models_normalize_names(self):
        opener = Opener(
            [
                {"keys": [{"id": "gemini", "name": "Gemini", "catalog_service_slug": "llm-google-ai", "proxy_url": "https://nyx.example/api/v1/proxy/gemini/{path}", "connected": True, "is_active": True, "inference": {"model_list": True}}]},
                {"models": [{"name": "models/gemini-2.5-pro"}, {"id": "gemini-2.5-flash"}, {"name": "models/gemini-2.5-pro"}]},
            ]
        )
        client = NyxID(base_url="https://nyx.example", token="secret", opener_factory=lambda: opener)
        service = client.services("agy")[0]
        self.assertEqual(client.models(service), ["gemini-2.5-pro", "gemini-2.5-flash"])

    def test_no_token_is_rejected(self):
        client = NyxID(base_url="https://nyx.example", token="", opener_factory=lambda: Opener([]))
        with self.assertRaises(DiscoveryError):
            client.services("codex")

    def test_redirect_is_rejected_without_forwarding(self):
        opener = Opener([HTTPError("https://nyx.example/api/v1/keys", 302, "redirect", {}, io.BytesIO())])
        client = NyxID(base_url="https://nyx.example", token="secret", opener_factory=lambda: opener)
        with self.assertRaises(DiscoveryError):
            client.services("codex")

    def test_cross_origin_proxy_is_rejected(self):
        opener = Opener([{"keys": [{"id": "bad", "catalog_service_slug": "llm-openai", "proxy_url": "https://evil.example/api/v1/proxy/bad/{path}", "connected": True, "is_active": True, "inference": {"wire_protocol": "openai_responses"}}]}])
        client = NyxID(base_url="https://nyx.example", token="secret", opener_factory=lambda: opener)
        with self.assertRaises(DiscoveryError):
            client.services("codex")


if __name__ == "__main__":
    unittest.main()

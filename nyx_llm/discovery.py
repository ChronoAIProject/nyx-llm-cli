"""Read the caller's active NyxID model connections.

Only the NyxID origin is contacted.  Requests use a redirect-free opener so a
misconfigured server cannot cause the bearer token to be sent to a different
origin.  The API returns proxy URLs containing the connection id.  They are
kept as ids instead of resolving by a mutable catalog slug.
"""

from __future__ import annotations

import json
import os
import urllib.error
import urllib.request
from dataclasses import dataclass
from typing import Any, Callable, Mapping
from urllib.parse import urlsplit, urlunsplit


DEFAULT_NYXID_BASE_URL = "https://nyx-api.chrono-ai.fun"
SUPPORTED_TOOLS = {"codex", "claude", "agy"}


class DiscoveryError(RuntimeError):
    """Raised when NyxID discovery cannot return a safe result."""


@dataclass(frozen=True)
class Service:
    id: str
    name: str
    base_url: str
    model_list: bool
    tool: str = ""
    protocol: str = ""
    catalog_slug: str = ""


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, request, fp, code, msg, headers, newurl):
        raise urllib.error.HTTPError(request.full_url, code, msg, headers, fp)


OpenerFactory = Callable[[], Any]


def _origin(url: str) -> tuple[str, str, int | None]:
    try:
        parsed = urlsplit(url)
        port = parsed.port
    except ValueError as exc:
        raise DiscoveryError("NYXID_BASE_URL has an invalid port") from exc
    if parsed.scheme not in {"http", "https"} or not parsed.netloc or parsed.username or parsed.password:
        raise DiscoveryError("NYXID_BASE_URL must be an absolute http(s) URL")
    return parsed.scheme.lower(), parsed.hostname.lower() if parsed.hostname else "", port


def _clean_base(value: str) -> str:
    parsed = urlsplit(value.rstrip("/"))
    if parsed.query or parsed.fragment:
        raise DiscoveryError("NyxID URL must not contain a query or fragment")
    _origin(value)
    return urlunsplit((parsed.scheme, parsed.netloc, parsed.path.rstrip("/"), "", ""))


def _proxy_base(proxy_url: str, nyxid_base: str) -> str:
    """Convert `{path}` discovery output into a connection root safely."""

    proxy = _clean_base(proxy_url)
    if _origin(proxy) != _origin(nyxid_base):
        raise DiscoveryError("NyxID returned a proxy URL on a different origin")
    return proxy[:-7] if proxy.endswith("/{path}") else proxy


class NyxID:
    def __init__(
        self,
        *,
        base_url: str | None = None,
        token: str | None = None,
        opener_factory: OpenerFactory | None = None,
    ) -> None:
        configured = base_url or os.environ.get("NYXID_BASE_URL", DEFAULT_NYXID_BASE_URL)
        self.base_url = _clean_base(configured)
        self.token = token if token is not None else os.environ.get("NYXID_TOKEN", "")
        self.opener_factory = opener_factory or (lambda: urllib.request.build_opener(_NoRedirect()))

    def _get_json(self, url: str) -> Any:
        if not self.token:
            raise DiscoveryError("NYXID_TOKEN is required for service discovery")
        if _origin(url) != _origin(self.base_url):
            raise DiscoveryError("refusing to send NyxID token to a different origin")
        request = urllib.request.Request(
            url,
            headers={"Authorization": f"Bearer {self.token}", "Accept": "application/json"},
            method="GET",
        )
        try:
            with self.opener_factory().open(request, timeout=20) as response:
                payload = response.read(4 * 1024 * 1024 + 1)
        except urllib.error.HTTPError as exc:
            if 300 <= exc.code < 400:
                raise DiscoveryError("NyxID returned a redirect, refusing to forward bearer token") from exc
            raise DiscoveryError(f"NyxID request failed with HTTP {exc.code}") from exc
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            raise DiscoveryError(f"NyxID request failed: {exc}") from exc
        if len(payload) > 4 * 1024 * 1024:
            raise DiscoveryError("NyxID response is too large")
        try:
            return json.loads(payload.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise DiscoveryError("NyxID returned invalid JSON") from exc

    @staticmethod
    def _matches(tool: str, key: Mapping[str, Any]) -> tuple[bool, str]:
        inference = key.get("inference") or {}
        protocol = str(inference.get("wire_protocol") or "")
        if tool == "codex":
            return protocol == "openai_responses", protocol
        if tool == "claude":
            return protocol == "anthropic_messages", protocol
        # The seeded Google catalog overlay declares generateContent and /models.
        return key.get("catalog_service_slug") == "llm-google-ai", protocol

    @staticmethod
    def _usable(key: Mapping[str, Any]) -> bool:
        if key.get("is_active") is False:
            return False
        if key.get("execution_unavailable_reason"):
            return False
        if key.get("credential_missing") is True:
            return False
        source = key.get("credential_source") or {}
        if source.get("type") == "org" and source.get("allowed") is False:
            return False
        if key.get("status") not in (None, "active"):
            return False
        if key.get("connection_status") not in (None, "active"):
            return False
        binding = key.get("credential_binding")
        platform_bound = binding == "platform" or (
            binding is None and key.get("auto_connected") and not key.get("api_key_id")
        )
        if platform_bound:
            return key.get("platform_key_available") is True
        return key.get("connected") is True

    def services(self, tool: str) -> list[Service]:
        if tool not in SUPPORTED_TOOLS:
            raise DiscoveryError(f"unsupported tool {tool!r}")
        payload = self._get_json(f"{self.base_url}/api/v1/keys")
        rows = payload.get("keys", []) if isinstance(payload, Mapping) else payload
        if not isinstance(rows, list):
            raise DiscoveryError("NyxID /keys response has no keys list")
        result: list[Service] = []
        for row in rows:
            if not isinstance(row, Mapping) or not self._usable(row):
                continue
            matched, protocol = self._matches(tool, row)
            if not matched:
                continue
            identifier = str(row.get("id") or "")
            proxy = str(row.get("proxy_url") or "")
            if not identifier or not proxy:
                continue
            result.append(
                Service(
                    id=identifier,
                    name=self._display_name(row, identifier),
                    base_url=_proxy_base(proxy, self.base_url),
                    # The seeded Google catalog predates the optional
                    # inference block but still exposes the proxy model list.
                    model_list=bool((row.get("inference") or {}).get("model_list")) or (
                        tool == "agy" and str(row.get("catalog_service_slug") or "").lower() == "llm-google-ai"
                    ),
                    tool=tool,
                    protocol=protocol,
                    catalog_slug=str(row.get("catalog_service_slug") or row.get("slug") or ""),
                )
            )
        return result

    @staticmethod
    def _display_name(key: Mapping[str, Any], identifier: str) -> str:
        label = str(key.get("label") or "").strip()
        catalog_name = str(key.get("catalog_service_name") or key.get("name") or key.get("slug") or identifier).strip()
        if label and label != catalog_name:
            return f"{label} · {catalog_name}"
        return label or catalog_name

    def models(self, service: Service) -> list[str]:
        if service.tool not in SUPPORTED_TOOLS:
            raise DiscoveryError("service is not associated with a supported tool")
        if not service.model_list:
            return []
        url = service.base_url.rstrip("/") + "/models"
        payload = self._get_json(url)
        rows = payload.get("data", payload.get("models", [])) if isinstance(payload, Mapping) else payload
        if not isinstance(rows, list):
            return []
        output: list[str] = []
        seen: set[str] = set()
        for row in rows:
            if isinstance(row, str):
                model = row
            elif isinstance(row, Mapping):
                model = str(row.get("id") or row.get("name") or "")
            else:
                continue
            model = model.removeprefix("models/").strip()
            if model and model not in seen:
                seen.add(model)
                output.append(model)
        return output


def services(tool: str) -> list[Service]:
    return NyxID().services(tool)


def models(service: Service) -> list[str]:
    return NyxID().models(service)

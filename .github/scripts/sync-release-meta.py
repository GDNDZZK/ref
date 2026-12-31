#!/usr/bin/env python3
"""Sync non-draft GitHub Releases into static JSON metadata for the release-meta branch.

Uses only the Python 3 standard library.
"""

from __future__ import annotations

import argparse
import contextlib
import functools
import hashlib
import http.client
import io
import json
import os
import re
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable

DEFAULT_REPOSITORY = "GDNDZZK/ref"
DEFAULT_API_URL = "https://api.github.com"
DEFAULT_USER_AGENT = "ref-release-meta-sync"
GITHUB_API_VERSION = "2022-11-28"
HTTP_TIMEOUT_SECS = 30
U64_MAX = (1 << 64) - 1

_ASCII_ID_RE = re.compile(r"^[A-Za-z0-9-]+$", re.ASCII)
_ASCII_DIGITS_RE = re.compile(r"^[0-9]+$", re.ASCII)
_HEX64_RE = re.compile(r"^[0-9a-fA-F]{64}$", re.ASCII)
_UNSAFE_TAG_CHARS_RE = re.compile(r"[^A-Za-z0-9._-]")
_MULTI_DOT_RE = re.compile(r"\.{2,}")
_REL_NEXT_RE = re.compile(r'^rel\s*=\s*"?next"?$', re.IGNORECASE)


def _parse_numeric_id(raw: str) -> int | None:
    if not raw or not _ASCII_DIGITS_RE.fullmatch(raw):
        return None
    if len(raw) > 1 and raw.startswith("0"):
        return None
    val = int(raw)
    if val > U64_MAX:
        return None
    return val


def strip_leading_v(raw: str) -> str:
    """Strip a single leading 'v' or 'V' prefix (aligned with semver.rs)."""
    if raw.startswith(("v", "V")):
        return raw[1:]
    return raw


@functools.total_ordering
@dataclass(frozen=True)
class SemVer:
    """Strict SemVer 2.0.0 version (ignoring +build in equality and ordering)."""

    major: int
    minor: int
    patch: int
    pre: tuple[tuple[int, int | str], ...]
    pre_str: str

    @classmethod
    def parse(cls, raw: str) -> SemVer | None:
        s = strip_leading_v(raw.strip())
        if "+" in s:
            without_build, build = s.split("+", 1)
            if not build:
                return None
            for seg in build.split("."):
                if not seg or not _ASCII_ID_RE.fullmatch(seg):
                    return None
        else:
            without_build = s

        if "-" in without_build:
            core, pre_str = without_build.split("-", 1)
        else:
            core, pre_str = without_build, None

        core_parts = core.split(".")
        if len(core_parts) != 3:
            return None
        major = _parse_numeric_id(core_parts[0])
        minor = _parse_numeric_id(core_parts[1])
        patch = _parse_numeric_id(core_parts[2])
        if major is None or minor is None or patch is None:
            return None

        pre_ids: list[tuple[int, int | str]] = []
        if pre_str is not None:
            if not pre_str:
                return None
            for seg in pre_str.split("."):
                if not seg or not _ASCII_ID_RE.fullmatch(seg):
                    return None
                if _ASCII_DIGITS_RE.fullmatch(seg):
                    num = _parse_numeric_id(seg)
                    if num is None:
                        return None
                    pre_ids.append((0, num))
                else:
                    pre_ids.append((1, seg))

        return cls(
            major=major,
            minor=minor,
            patch=patch,
            pre=tuple(pre_ids),
            pre_str=pre_str or "",
        )

    def sort_key(self) -> tuple[int, int, int, int, tuple[tuple[int, int | str], ...]]:
        # Release (1) > prerelease (0).
        return (self.major, self.minor, self.patch, 1 if not self.pre else 0, self.pre)

    def is_prerelease(self) -> bool:
        return bool(self.pre)

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, SemVer):
            return NotImplemented
        return self.sort_key() == other.sort_key()

    def __lt__(self, other: object) -> bool:
        if not isinstance(other, SemVer):
            return NotImplemented
        return self.sort_key() < other.sort_key()

    def __str__(self) -> str:
        base = f"{self.major}.{self.minor}.{self.patch}"
        if self.pre_str:
            return f"{base}-{self.pre_str}"
        return base


def _is_valid_meta_path(path: str) -> bool:
    """Validate a relative metadata path (aligned with validate_meta_path in github.rs)."""
    return (
        bool(path)
        and not path.startswith("/")
        and ".." not in path
        and "\\" not in path
        and "?" not in path
        and "#" not in path
        and not any(c.isspace() or ord(c) < 0x20 or ord(c) == 0x7F for c in path)
    )


def release_path_for_tag(tag: str) -> str:
    """Map a release tag to its relative metadata JSON path."""
    sv = SemVer.parse(tag)
    if sv is not None:
        if sv.pre:
            rel_path = f"releases/{sv.major}/{sv.minor}/{sv.patch}/{sv.pre_str}.json"
        else:
            rel_path = f"releases/{sv.major}/{sv.minor}/{sv.patch}/release.json"
        if not _is_valid_meta_path(rel_path):
            raise ValueError(f"cannot map tag {tag!r} to a safe release path")
        return rel_path

    safe = _UNSAFE_TAG_CHARS_RE.sub("_", tag.strip())
    if safe in ("", ".", ".."):
        raise ValueError(f"cannot map tag {tag!r} to a safe release path")
    if ".." in safe:
        safe = _MULTI_DOT_RE.sub("_", safe)
    if safe.endswith("."):
        safe = f"{safe[:-1]}_"
    if not safe or safe == "." or ".." in safe:
        raise ValueError(f"cannot map tag {tag!r} to a safe release path")
    rel_path = f"releases/other/{safe}.json"
    if not _is_valid_meta_path(rel_path):
        raise ValueError(f"cannot map tag {tag!r} to a safe release path")
    return rel_path


def parse_sha256sums(contents: str) -> dict[str, str]:
    """Parse SHA256SUMS text into {basename: lowercase_64hex} (aligned with apply.rs)."""
    result: dict[str, str] = {}
    for line in contents.splitlines():
        trimmed = line.strip()
        if not trimmed or trimmed.startswith("#"):
            continue
        parts = trimmed.split(None, 1)
        if len(parts) != 2:
            continue
        digest = parts[0].strip()
        rest = parts[1].strip()
        if not _HEX64_RE.fullmatch(digest):
            continue
        entry = rest[1:].strip() if rest.startswith("*") else rest
        if entry.startswith("./"):
            entry = entry[2:]
        basename = re.split(r"[/\\]", entry)[-1]
        if basename and basename not in result:
            result[basename] = digest.lower()
    return result


def parse_link_next(link_header: str | None) -> str | None:
    """Extract rel=\"next\" URL from an HTTP Link header."""
    if not link_header:
        return None
    for part in link_header.split(","):
        segments = [seg.strip() for seg in part.split(";")]
        if not segments or not (segments[0].startswith("<") and segments[0].endswith(">")):
            continue
        url = segments[0][1:-1].strip()
        for param in segments[1:]:
            if _REL_NEXT_RE.fullmatch(param):
                return url
    return None


class _CrossHostAuthStripRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Strip Authorization header when redirected to a different host (e.g. GitHub -> S3)."""

    def redirect_request(
        self,
        req: urllib.request.Request,
        fp: Any,
        code: int,
        msg: str,
        headers: Any,
        newurl: str,
    ) -> urllib.request.Request | None:
        new_req = super().redirect_request(req, fp, code, msg, headers, newurl)
        if new_req is None:
            return None
        old_host = urllib.parse.urlsplit(req.full_url).netloc.lower()
        new_host = urllib.parse.urlsplit(new_req.full_url).netloc.lower()
        if old_host != new_host:
            for key in list(new_req.headers.keys()):
                if key.lower() == "authorization":
                    del new_req.headers[key]
            for key in list(new_req.unredirected_hdrs.keys()):
                if key.lower() == "authorization":
                    del new_req.unredirected_hdrs[key]
        return new_req


_HTTP_OPENER = urllib.request.build_opener(_CrossHostAuthStripRedirectHandler())


def _http_get(url: str, headers: dict[str, str]) -> tuple[bytes, Any]:
    req = urllib.request.Request(url, headers=headers, method="GET")
    try:
        with _HTTP_OPENER.open(req, timeout=HTTP_TIMEOUT_SECS) as resp:
            return resp.read(), resp.headers
    except (urllib.error.URLError, http.client.HTTPException, TimeoutError, OSError) as err:
        raise RuntimeError(f"network error fetching {url}: {err}") from err


def _github_headers(token: str | None, accept: str) -> dict[str, str]:
    headers = {
        "Accept": accept,
        "User-Agent": DEFAULT_USER_AGENT,
        "X-GitHub-Api-Version": GITHUB_API_VERSION,
    }
    if token:
        headers["Authorization"] = f"Bearer {token}"
    return headers


def fetch_all_releases(
    api_url: str,
    repository: str,
    token: str | None,
) -> list[dict[str, Any]]:
    """Fetch all GitHub Releases following Link rel=\"next\" pagination."""
    base = api_url.rstrip("/")
    next_url: str | None = f"{base}/repos/{repository}/releases?per_page=100"
    headers = _github_headers(token, "application/vnd.github+json")

    all_releases: list[dict[str, Any]] = []
    visited: set[str] = set()
    while next_url:
        if next_url in visited:
            break
        visited.add(next_url)
        raw_bytes, resp_headers = _http_get(next_url, headers)
        page = json.loads(raw_bytes.decode("utf-8"))
        if not isinstance(page, list):
            raise RuntimeError(f"unexpected GitHub releases payload type: {type(page).__name__}")
        all_releases.extend(page)
        next_url = parse_link_next(resp_headers.get("Link"))
    return all_releases


def fetch_sha256sums_for_asset(asset: dict[str, Any], token: str | None) -> str:
    """Download SHA256SUMS asset text."""
    api_asset_url = asset.get("url")
    if isinstance(api_asset_url, str) and api_asset_url.strip():
        headers = _github_headers(token, "application/octet-stream")
        raw_bytes, _ = _http_get(api_asset_url, headers)
        return raw_bytes.decode("utf-8")

    download_url = asset.get("browser_download_url")
    if isinstance(download_url, str) and download_url.strip():
        headers = {"User-Agent": DEFAULT_USER_AGENT}
        raw_bytes, _ = _http_get(download_url, headers)
        return raw_bytes.decode("utf-8")

    raise RuntimeError("SHA256SUMS asset is missing both 'url' and 'browser_download_url'")


def _release_sort_key(item: tuple[SemVer | None, dict[str, Any]]) -> tuple[Any, ...]:
    sv, detail = item
    published_at = detail["published_at"]
    tag = detail["tag"]
    if sv is not None:
        return (1, sv.sort_key(), published_at, tag)
    return (0, (), published_at, tag)


def build_metadata(
    raw_releases: list[dict[str, Any]],
    sha256sums_loader: Callable[[dict[str, Any]], str],
    generated_at: str | None = None,
) -> tuple[dict[str, Any], dict[str, dict[str, Any]]]:
    """Filter, deduplicate, sort, and build index.json + per-release JSON objects."""
    deduped: list[dict[str, Any]] = []
    seen_tags: set[str] = set()
    for rel in raw_releases:
        if not isinstance(rel, dict):
            continue
        if rel.get("draft") is True:
            continue
        raw_tag = rel.get("tag_name")
        if not isinstance(raw_tag, str) or not raw_tag.strip():
            continue
        if raw_tag in seen_tags:
            continue
        seen_tags.add(raw_tag)
        deduped.append(rel)

    built: list[tuple[SemVer | None, dict[str, Any]]] = []
    for rel in deduped:
        tag = str(rel["tag_name"])
        raw_name = rel.get("name")
        name = raw_name if isinstance(raw_name, str) and raw_name.strip() else tag
        raw_published = rel.get("published_at")
        raw_created = rel.get("created_at")
        if isinstance(raw_published, str) and raw_published:
            published_at = raw_published
        elif isinstance(raw_created, str) and raw_created:
            published_at = raw_created
        else:
            published_at = ""
        prerelease = bool(rel.get("prerelease", False))
        raw_html_url = rel.get("html_url")
        html_url = raw_html_url if isinstance(raw_html_url, str) else ""
        raw_body = rel.get("body")
        body = raw_body if isinstance(raw_body, str) else ""

        raw_assets = rel.get("assets")
        if not isinstance(raw_assets, list):
            raw_assets = []

        sha_map: dict[str, str] = {}
        for asset in raw_assets:
            if isinstance(asset, dict) and asset.get("name") == "SHA256SUMS":
                try:
                    sha_text = sha256sums_loader(asset)
                except Exception as err:
                    raise RuntimeError(
                        f"failed to load SHA256SUMS for tag {tag!r}: {err}"
                    ) from err
                sha_map = parse_sha256sums(sha_text)
                break

        assets_out: list[dict[str, Any]] = []
        for asset in raw_assets:
            if not isinstance(asset, dict):
                continue
            asset_name = asset.get("name")
            if not isinstance(asset_name, str) or not asset_name or asset_name == "SHA256SUMS":
                continue
            asset_size = asset.get("size", 0)
            asset_url = asset.get("browser_download_url")
            assets_out.append(
                {
                    "name": asset_name,
                    "size": int(asset_size) if isinstance(asset_size, (int, float)) else 0,
                    "url": asset_url if isinstance(asset_url, str) else "",
                    "sha256": sha_map.get(asset_name),
                }
            )
        assets_out.sort(key=lambda a: (a["name"], a["url"]))

        detail = {
            "tag": tag,
            "name": name,
            "published_at": published_at,
            "prerelease": prerelease,
            "html_url": html_url,
            "body": body,
            "assets": assets_out,
        }
        built.append((SemVer.parse(tag), detail))

    built.sort(key=_release_sort_key, reverse=True)

    index_releases: list[dict[str, Any]] = []
    release_files: dict[str, dict[str, Any]] = {}
    for _, detail in built:
        tag = detail["tag"]
        try:
            rel_path = release_path_for_tag(tag)
        except ValueError as err:
            print(
                f"warning: skipping tag {tag!r}: {err}",
                file=sys.stderr,
            )
            continue
        if rel_path in release_files:
            print(
                f"warning: skipping tag {tag!r} because path {rel_path!r} collides with higher-ranked release {release_files[rel_path]['tag']!r}",
                file=sys.stderr,
            )
            continue
        release_files[rel_path] = detail
        index_releases.append(
            {
                "tag": tag,
                "prerelease": detail["prerelease"],
                "published_at": detail["published_at"],
                "path": rel_path,
            }
        )

    latest_all = index_releases[0]["tag"] if index_releases else None
    latest_stable = next(
        (entry["tag"] for entry in index_releases if not entry["prerelease"]),
        None,
    )

    if generated_at is None:
        generated_at = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")

    index_obj = {
        "schema_version": 1,
        "generated_at": generated_at,
        "latest_stable": latest_stable,
        "latest_all": latest_all,
        "releases": index_releases,
    }
    return index_obj, release_files


RC12 = "v0.3.0-rc.12"


def rc12_names() -> set[str]:
    names = set()
    for arch in ("aarch64", "x86_64"):
        for platform in ("apple-darwin", "unknown-linux-gnu", "pc-windows-msvc"):
            target = f"{arch}-{platform}"
            suffix = "tar.gz"
            if platform == "pc-windows-msvc":
                names.add(f"ref-setup-{RC12}-{target}.exe")
                suffix = "zip"
            names.update(f"ref-{kind}-{RC12}-{target}.{suffix}" for kind in ("tui", "web", "gui", "all"))
    return names


def rc12_assets(raw: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    matches = [r for r in raw if r.get("tag_name") == RC12]
    if not matches:
        return {}
    release, = matches
    if release.get("draft") is not False or release.get("prerelease") is not True or release.get("name") != RC12:
        raise RuntimeError("expected a published rc.12 prerelease")
    assets = {a["name"]: a for a in release["assets"]}
    if len(release["assets"]) != 27 or assets.keys() != rc12_names() | {"SHA256SUMS"}:
        raise RuntimeError("unexpected rc.12 assets")
    for name, asset in assets.items():
        if asset["state"] != "uploaded" or asset["size"] <= 0 or not re.fullmatch("sha256:[0-9a-f]{64}", asset["digest"]):
            raise RuntimeError(f"invalid uploaded rc.12 asset: {name}")
    return assets


def canonical_manifest(checks: dict[str, str]) -> str:
    return "".join(f"{checks[name]}  {name}\n" for name in sorted(checks))


def committed_rc12(previous: Path, old: dict) -> str:
    entries = [r for r in old["releases"] if r["tag"] == RC12]
    if not entries:
        return ""
    path = release_path_for_tag(RC12)
    if len(entries) != 1:
        raise RuntimeError("duplicate committed rc.12 index entry")
    if entries[0]["path"] != path or entries[0]["prerelease"] is not True:
        raise RuntimeError("invalid committed rc.12 index entry")

    detail = json.loads((previous / path).read_text(encoding="utf-8"))
    if detail["tag"] != RC12 or detail["prerelease"] is not True:
        raise RuntimeError("invalid committed rc.12 detail")
    checks = {a["name"]: a["sha256"] for a in detail["assets"]}
    if len(detail["assets"]) != 26 or checks.keys() != rc12_names():
        raise RuntimeError("invalid committed rc.12 asset set")
    valid = all(isinstance(v, str) and re.fullmatch(r"[0-9a-f]{64}", v) for v in checks.values())
    if not valid or len(set(checks.values())) != 26:
        raise RuntimeError("invalid committed rc.12 asset digests")
    return hashlib.sha256(canonical_manifest(checks).encode("ascii")).hexdigest()


def expected_rc12(committed: str, supplied: str, *, publishing: bool, reading: bool) -> str:
    if not publishing and not committed:
        raise RuntimeError("rc.12 not indexed; first publication requires release.yml acceptance")
    if reading and not publishing and not supplied:
        return committed
    if not supplied:
        raise RuntimeError("missing rc.12 acceptance digest" if reading else "missing rc.12 readback digest")
    if committed and committed != supplied:
        raise RuntimeError("rc.12 digest differs from committed release-meta")
    return supplied


def rc12_manifest(assets: dict, text: str, expected: str) -> dict[str, str]:
    digest = hashlib.sha256(text.encode("ascii")).hexdigest()
    if digest != expected or assets["SHA256SUMS"]["digest"] != "sha256:" + digest:
        raise RuntimeError("rc.12 manifest digest mismatch")
    checks = {name: assets[name]["digest"][7:] for name in rc12_names()}
    if text != canonical_manifest(checks) or len(set(checks.values())) != 26:
        raise RuntimeError("invalid rc.12 manifest or asset digest")
    return checks


def readback(assets: dict, token: str | None, expected: str) -> None:
    manifest = assets["SHA256SUMS"]
    text = fetch_sha256sums_for_asset(manifest, token)
    checks = rc12_manifest(assets, text, expected)
    for name, digest in checks.items():
        asset = assets[name]
        request = urllib.request.Request(asset["browser_download_url"], headers={"User-Agent": DEFAULT_USER_AGENT})
        with urllib.request.urlopen(request, timeout=HTTP_TIMEOUT_SECS) as stream:
            actual = hashlib.file_digest(stream, "sha256").hexdigest()
        if actual != digest:
            raise RuntimeError(f"download digest mismatch: {name}")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="ascii") as output:
        print(f"manifest={expected}", file=output)


def check_rc12(index: dict, files: dict, checks: dict, old: dict, publishing: bool) -> None:
    detail = files[release_path_for_tag(RC12)]
    digests = {a["name"]: a["sha256"] for a in detail["assets"]}
    if detail["tag"] != RC12 or not detail["prerelease"] or len(detail["assets"]) != 26 or digests != checks:
        raise RuntimeError("rc.12 detail mismatch")
    if publishing and (index["latest_all"] != RC12 or index["latest_stable"] != old["latest_stable"]):
        raise RuntimeError("unexpected latest release while publishing rc.12")


def _dump_json(obj: Any) -> str:
    return json.dumps(obj, indent=2, ensure_ascii=False) + "\n"


def _index_without_generated_at(index_obj: dict[str, Any]) -> dict[str, Any]:
    return {k: v for k, v in index_obj.items() if k != "generated_at"}


def _collect_existing_release_files(base_dir: Path) -> dict[str, str]:
    releases_root = base_dir / "releases"
    if not releases_root.is_dir():
        return {}
    existing: dict[str, str] = {}
    for path in releases_root.rglob("*.json"):
        if path.is_file():
            rel = path.relative_to(base_dir).as_posix()
            try:
                existing[rel] = path.read_text(encoding="utf-8")
            except FileNotFoundError:
                continue
            except (OSError, UnicodeDecodeError) as err:
                print(
                    f"warning: failed to read existing metadata file {path}: {err}",
                    file=sys.stderr,
                )
                existing[rel] = ""
    return existing


def write_metadata(
    output_dir: Path,
    index_obj: dict[str, Any],
    release_files: dict[str, dict[str, Any]],
    existing_dir: Path | None = None,
) -> bool:
    """Write index.json and releases/**/*.json with idempotent generated_at debounce.

    Returns True if semantic content changed compared to existing_dir, False if unchanged.
    """
    compare_dir = existing_dir if existing_dir is not None else output_dir
    desired_release_texts = {rel: _dump_json(detail) for rel, detail in release_files.items()}

    semantic_unchanged = False
    existing_index_path = compare_dir / "index.json"
    if existing_index_path.is_file():
        try:
            existing_index = json.loads(existing_index_path.read_text(encoding="utf-8"))
        except FileNotFoundError:
            existing_index = None
        except (OSError, UnicodeDecodeError, json.JSONDecodeError) as err:
            print(
                f"warning: failed to read existing index {existing_index_path}: {err}",
                file=sys.stderr,
            )
            existing_index = None

        if isinstance(existing_index, dict) and isinstance(existing_index.get("generated_at"), str):
            if _index_without_generated_at(existing_index) == _index_without_generated_at(index_obj):
                existing_release_texts = _collect_existing_release_files(compare_dir)
                if existing_release_texts == desired_release_texts:
                    index_obj = dict(index_obj)
                    index_obj["generated_at"] = existing_index["generated_at"]
                    semantic_unchanged = True

    output_dir.mkdir(parents=True, exist_ok=True)

    # Write or update release files.
    for rel_path, content in desired_release_texts.items():
        target = output_dir / rel_path
        target.parent.mkdir(parents=True, exist_ok=True)
        if not target.is_file() or target.read_text(encoding="utf-8") != content:
            target.write_text(content, encoding="utf-8")

    # Remove stale release JSON files and prune empty directories under releases/.
    releases_root = output_dir / "releases"
    if releases_root.is_dir():
        for path in list(releases_root.rglob("*.json")):
            if not path.is_file():
                continue
            rel = path.relative_to(output_dir).as_posix()
            if rel not in desired_release_texts:
                path.unlink()

        for dirpath, _, _ in os.walk(releases_root, topdown=False):
            d = Path(dirpath)
            try:
                if not any(d.iterdir()):
                    d.rmdir()
            except FileNotFoundError:
                pass
            except OSError as err:
                print(
                    f"warning: failed to prune empty directory {d}: {err}",
                    file=sys.stderr,
                )

    # Write or update index.json.
    index_text = _dump_json(index_obj)
    index_path = output_dir / "index.json"
    if not index_path.is_file() or index_path.read_text(encoding="utf-8") != index_text:
        index_path.write_text(index_text, encoding="utf-8")

    return not semantic_unchanged


def run_self_test() -> None:
    """Offline self-test suite covering SemVer, path mapping, SHA256SUMS, and idempotent writes."""
    # 1. SemVer parsing: valid & invalid cases matching semver.rs
    assert str(SemVer.parse("v0.2.7")) == "0.2.7"
    assert str(SemVer.parse("V1.2.3-rc.10+build.42")) == "1.2.3-rc.10"
    assert SemVer.parse("0.2.7-dev").is_prerelease()  # type: ignore[union-attr]
    assert not SemVer.parse("0.2.7").is_prerelease()  # type: ignore[union-attr]
    assert SemVer.parse("v0.2.7-rc.0") is not None

    for bad in (
        "",
        "v",
        "0.2",
        "0.2.7.1",
        "01.2.3",
        "1.02.3",
        "1.2.03",
        "1.2.3-",
        "1.2.3-rc..1",
        "1.2.3-rc.01",
        "1.2.3+",
        "1.2.3+build..1",
        "1.2.3-rc_1",
        "vv1.2.3",
        "1.2.x",
        "1.2.3-rc.²",
    ):
        assert SemVer.parse(bad) is None, f"expected invalid SemVer: {bad!r}"

    # 2. SemVer ordering
    ordered = [
        "0.2.6",
        "0.2.7-1",
        "0.2.7-alpha",
        "0.2.7-alpha.1",
        "0.2.7-alpha.beta",
        "0.2.7-beta",
        "0.2.7-beta.2",
        "0.2.7-beta.11",
        "0.2.7-dev",
        "0.2.7-rc.0",
        "0.2.7-rc.1",
        "0.2.7-rc.2",
        "0.2.7-rc.10",
        "0.2.7",
        "0.2.8-rc.1",
        "0.3.0",
        "1.0.0",
    ]
    for a_raw, b_raw in zip(ordered, ordered[1:]):
        a = SemVer.parse(a_raw)
        b = SemVer.parse(b_raw)
        assert a is not None and b is not None
        assert a < b, f"expected {a_raw} < {b_raw}"

    c = SemVer.parse("v0.2.7+sha.abc123")
    d = SemVer.parse("0.2.7+sha.def456")
    assert c == d and not (c < d) and not (d < c)  # type: ignore[operator]

    # 3. Path mapping
    assert release_path_for_tag("v0.2.6") == "releases/0/2/6/release.json"
    assert release_path_for_tag("v0.2.7+build.1") == "releases/0/2/7/release.json"
    assert release_path_for_tag("v0.2.7-rc.11") == "releases/0/2/7/rc.11.json"
    assert release_path_for_tag("v0.2.7-rc.0") == "releases/0/2/7/rc.0.json"
    assert release_path_for_tag("v0.2.7-beta.1+meta.9") == "releases/0/2/7/beta.1.json"
    assert release_path_for_tag("nightly/2026-12-13") == "releases/other/nightly_2026-12-13.json"
    assert release_path_for_tag("custom tag!") == "releases/other/custom_tag_.json"
    assert release_path_for_tag("a..b") == "releases/other/a_b.json"
    assert release_path_for_tag("a...b") == "releases/other/a_b.json"
    assert release_path_for_tag("..foo") == "releases/other/_foo.json"
    assert release_path_for_tag("foo..") == "releases/other/foo_.json"
    assert release_path_for_tag("foo.") == "releases/other/foo_.json"
    assert release_path_for_tag("../secret") == "releases/other/__secret.json"
    for mapped_tag in ("a..b", "a...b", "..foo", "foo..", "foo.", "../secret", "nightly/2026-12-13"):
        mapped = release_path_for_tag(mapped_tag)
        assert ".." not in mapped, f"mapped path unexpectedly contains '..': {mapped!r}"
        assert _is_valid_meta_path(mapped), f"mapped path failed validation: {mapped!r}"
    for bad_tag in ("", "   ", ".", ".."):
        try:
            release_path_for_tag(bad_tag)
        except ValueError:
            pass
        else:
            raise AssertionError(f"expected ValueError for {bad_tag!r}")

    # 4. SHA256SUMS parsing
    h1 = "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855"
    h2 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    win_zip = "ref-all-v0.2.6-x86_64-pc-windows-msvc.zip"
    win_setup = "ref-setup-v0.2.6-x86_64-pc-windows-msvc.exe"
    zip_hash, setup_hash = "a1" * 32, "b2" * 32
    sums_text = (
        "malformed-line-without-whitespace\n"
        "\n"
        "# comment\n"
        f"{h1}  ref-all-v0.2.7-x86_64-unknown-linux-gnu.tar.gz\n"
        f"{h2} *./dist/ref-gui-v0.2.7-x86_64-pc-windows-msvc.zip\n"
        f"{setup_hash}  {win_setup}\n"
        f"{zip_hash}  {win_zip}\n"
        "badhash  broken.tar.gz\n"
    )
    parsed_sums = parse_sha256sums(sums_text)
    assert parsed_sums == {
        "ref-all-v0.2.7-x86_64-unknown-linux-gnu.tar.gz": h1.lower(),
        "ref-gui-v0.2.7-x86_64-pc-windows-msvc.zip": h2,
        win_zip: zip_hash,
        win_setup: setup_hash,
    }

    # 5. Link header parsing
    assert (
        parse_link_next(
            '<https://api.github.com/repos/GDNDZZK/ref/releases?per_page=100&page=2>; rel="next", '
            '<https://api.github.com/repos/GDNDZZK/ref/releases?per_page=100&page=5>; rel="last"'
        )
        == "https://api.github.com/repos/GDNDZZK/ref/releases?per_page=100&page=2"
    )
    assert (
        parse_link_next(
            '<https://api.github.com/repos/GDNDZZK/ref/releases?per_page=100&page=1>; rel="prev"'
        )
        is None
    )

    # 6. Draft filtering, dedup, sorting, asset filtering, Chinese text, and idempotent directory sync
    sample_raw = [
        {
            "tag_name": "v0.2.6",
            "name": "   ",
            "published_at": "2026-12-01T00:00:00Z",
            "prerelease": False,
            "draft": False,
            "html_url": "https://github.com/GDNDZZK/ref/releases/tag/v0.2.6",
            "body": "正式版发布说明",
            "assets": [
                {
                    "name": "SHA256SUMS",
                    "size": 128,
                    "browser_download_url": "https://example.invalid/SHA256SUMS",
                },
                {
                    "name": "ref-all-v0.2.7-x86_64-unknown-linux-gnu.tar.gz",
                    "size": 1024,
                    "browser_download_url": "https://example.invalid/linux.tar.gz",
                },
                {"name": win_setup, "size": 2048, "browser_download_url": "https://example.invalid/setup.exe"},
                {"name": win_zip, "size": 1800, "browser_download_url": "https://example.invalid/all.zip"},
                {
                    "name": "unhashed.bin",
                    "size": 42,
                    "browser_download_url": "https://example.invalid/unhashed.bin",
                },
            ],
        },
        # Duplicate tag should be ignored.
        {
            "tag_name": "v0.2.6",
            "name": "duplicate",
            "published_at": "2026-12-02T00:00:00Z",
            "prerelease": False,
            "draft": False,
            "html_url": "https://example.invalid/dup",
            "body": "dup",
            "assets": [],
        },
        # Draft should be filtered out.
        {
            "tag_name": "v9.9.9",
            "name": "draft",
            "published_at": "2026-12-13T00:00:00Z",
            "prerelease": False,
            "draft": True,
            "html_url": "https://example.invalid/draft",
            "body": "draft",
            "assets": [],
        },
        {
            "tag_name": "v0.2.7-rc.11",
            "name": "v0.2.7-rc.11",
            "published_at": "2026-12-13T14:32:45Z",
            "prerelease": True,
            "draft": False,
            "html_url": "https://github.com/GDNDZZK/ref/releases/tag/v0.2.7-rc.11",
            "body": None,
            "assets": [],
        },
        {
            "tag_name": "v0.2.7-rc.2",
            "name": None,
            "published_at": None,
            "prerelease": True,
            "draft": False,
            "html_url": "https://github.com/GDNDZZK/ref/releases/tag/v0.2.7-rc.2",
            "body": "",
            "assets": [],
        },
        {
            "tag_name": "nightly/2026-12-14",
            "name": "Nightly",
            "published_at": "2026-12-14T00:00:00Z",
            "prerelease": True,
            "draft": False,
            "html_url": "https://github.com/GDNDZZK/ref/releases/tag/nightly/2026-12-14",
            "body": "nightly",
            "assets": [],
        },
        {
            "tag_name": "legacy-a",
            "name": "Legacy A",
            "published_at": "2026-12-14T00:00:00Z",
            "prerelease": False,
            "draft": False,
            "html_url": "https://github.com/GDNDZZK/ref/releases/tag/legacy-a",
            "body": "",
            "assets": [],
        },
    ]

    index1, files1 = build_metadata(
        sample_raw,
        sha256sums_loader=lambda _asset: sums_text,
        generated_at="2026-12-13T16:10:00Z",
    )
    assert index1["schema_version"] == 1
    assert index1["latest_all"] == "v0.2.7-rc.11"
    assert index1["latest_stable"] == "v0.2.6"
    assert [r["tag"] for r in index1["releases"]] == [
        "v0.2.7-rc.11",
        "v0.2.7-rc.2",
        "v0.2.6",
        "nightly/2026-12-14",
        "legacy-a",
    ]
    assert list(index1["releases"][0].keys()) == ["tag", "prerelease", "published_at", "path"]
    for entry in index1["releases"]:
        assert entry["published_at"] == files1[entry["path"]]["published_at"]
    assert index1["releases"][0]["published_at"] == "2026-12-13T14:32:45Z"
    assert index1["releases"][1]["published_at"] == ""
    v026 = files1["releases/0/2/6/release.json"]
    assert v026["name"] == "v0.2.6"
    assert v026["body"] == "正式版发布说明"
    assert [a["name"] for a in v026["assets"]] == [
        win_zip,
        "ref-all-v0.2.7-x86_64-unknown-linux-gnu.tar.gz",
        win_setup,
        "unhashed.bin",
    ]
    assert [a["sha256"] for a in v026["assets"]] == [zip_hash, h1.lower(), setup_hash, None]

    v027_rc2 = files1["releases/0/2/7/rc.2.json"]
    assert v027_rc2["name"] == "v0.2.7-rc.2"
    assert v027_rc2["published_at"] == ""
    assert v027_rc2["body"] == ""

    fallback_index, fallback_files = build_metadata(
        [
            {
                "tag_name": "v0.2.5",
                "name": "v0.2.5",
                "published_at": None,
                "created_at": "2026-11-10T09:00:00Z",
                "prerelease": False,
                "draft": False,
                "html_url": "https://github.com/GDNDZZK/ref/releases/tag/v0.2.5",
                "body": "",
                "assets": [],
            }
        ],
        sha256sums_loader=lambda _asset: sums_text,
        generated_at="2026-12-13T16:10:00Z",
    )
    assert fallback_index["releases"][0]["published_at"] == "2026-11-10T09:00:00Z"
    assert fallback_files["releases/0/2/5/release.json"]["published_at"] == "2026-11-10T09:00:00Z"
    with tempfile.TemporaryDirectory() as tmp:
        out_dir = Path(tmp) / "meta"
        changed = write_metadata(out_dir, index1, files1)
        assert changed is True
        assert (out_dir / "releases/0/2/6/release.json").read_text(encoding="utf-8").find("正式版发布说明") != -1

        # Re-running with identical semantic content and newer timestamp preserves generated_at.
        index2, files2 = build_metadata(
            sample_raw,
            sha256sums_loader=lambda _asset: sums_text,
            generated_at="2026-12-13T18:00:00Z",
        )
        changed2 = write_metadata(out_dir, index2, files2)
        assert changed2 is False
        disk_index2 = json.loads((out_dir / "index.json").read_text(encoding="utf-8"))
        assert disk_index2["generated_at"] == "2026-12-13T16:10:00Z"
        assert disk_index2["releases"] == index1["releases"]

        # Writing to a separate output_dir with --existing-dir also preserves generated_at.
        out_dir_copy = Path(tmp) / "meta-copy"
        changed_copy = write_metadata(out_dir_copy, index2, files2, existing_dir=out_dir)
        assert changed_copy is False
        disk_index_copy = json.loads((out_dir_copy / "index.json").read_text(encoding="utf-8"))
        assert disk_index_copy["generated_at"] == "2026-12-13T16:10:00Z"

        # Deleting a release removes its stale file, prunes empty dirs, and updates generated_at.
        trimmed_raw = [r for r in sample_raw if r["tag_name"] not in ("v0.2.6", "nightly/2026-12-14")]
        index3, files3 = build_metadata(
            trimmed_raw,
            sha256sums_loader=lambda _asset: sums_text,
            generated_at="2026-12-13T19:00:00Z",
        )
        changed3 = write_metadata(out_dir, index3, files3)
        assert changed3 is True
        assert not (out_dir / "releases/0/2/6/release.json").exists()
        assert not (out_dir / "releases/0/2/6").exists()
        assert not (out_dir / "releases/other/nightly_2026-12-14.json").exists()
        assert (out_dir / "releases/other/legacy-a.json").is_file()
        disk_index3 = json.loads((out_dir / "index.json").read_text(encoding="utf-8"))
        assert disk_index3["generated_at"] == "2026-12-13T19:00:00Z"
        assert disk_index3["latest_stable"] == "legacy-a"

    # 7. Unmappable tags are skipped with warning; non-SemVer '..' tags map safely without '..';
    #    legacy releases without SHA256SUMS keep sha256=None, while SHA256SUMS download failure raises.
    resilience_raw = [
        {
            "tag_name": "v0.2.8",
            "name": "v0.2.8",
            "published_at": "2026-12-14T10:00:00Z",
            "prerelease": False,
            "draft": False,
            "html_url": "https://github.com/GDNDZZK/ref/releases/tag/v0.2.8",
            "body": "ok release",
            "assets": [
                {
                    "name": "SHA256SUMS",
                    "size": 128,
                    "browser_download_url": "https://example.invalid/ok/SHA256SUMS",
                },
                {
                    "name": "ref-all-v0.2.7-x86_64-unknown-linux-gnu.tar.gz",
                    "size": 1024,
                    "browser_download_url": "https://example.invalid/ok/linux.tar.gz",
                },
            ],
        },
        {
            "tag_name": "v0.2.4",
            "name": "v0.2.4",
            "published_at": "2026-10-01T00:00:00Z",
            "prerelease": False,
            "draft": False,
            "html_url": "https://github.com/GDNDZZK/ref/releases/tag/v0.2.4",
            "body": "legacy release without SHA256SUMS",
            "assets": [
                {
                    "name": "ref-all-v0.2.7-x86_64-unknown-linux-gnu.tar.gz",
                    "size": 1024,
                    "browser_download_url": "https://example.invalid/legacy/linux.tar.gz",
                },
            ],
        },
        {
            "tag_name": "a..b",
            "name": "Double Dot Tag",
            "published_at": "2026-11-02T00:00:00Z",
            "prerelease": False,
            "draft": False,
            "html_url": "https://github.com/GDNDZZK/ref/releases/tag/a..b",
            "body": "",
            "assets": [],
        },
        {
            "tag_name": "..",
            "name": "Invalid DotDot Tag",
            "published_at": "2026-11-03T00:00:00Z",
            "prerelease": False,
            "draft": False,
            "html_url": "https://github.com/GDNDZZK/ref/releases/tag/..",
            "body": "",
            "assets": [],
        },
    ]

    def _flaky_sha_loader(asset: dict[str, Any]) -> str:
        url = str(asset.get("browser_download_url", ""))
        if "/broken/" in url:
            raise RuntimeError("HTTP 404 fetching SHA256SUMS")
        return sums_text

    stderr_buf = io.StringIO()
    with contextlib.redirect_stderr(stderr_buf):
        res_index, res_files = build_metadata(
            resilience_raw,
            sha256sums_loader=_flaky_sha_loader,
            generated_at="2026-12-14T12:00:00Z",
        )
    stderr_text = stderr_buf.getvalue()
    assert "skipping tag '..'" in stderr_text
    assert [r["tag"] for r in res_index["releases"]] == ["v0.2.8", "v0.2.4", "a..b"]
    for entry in res_index["releases"]:
        assert ".." not in entry["path"]
        assert _is_valid_meta_path(entry["path"])
    assert res_files["releases/0/2/8/release.json"]["assets"][0]["sha256"] == h1.lower()
    assert res_files["releases/0/2/4/release.json"]["assets"][0]["sha256"] is None
    assert "releases/other/a_b.json" in res_files

    broken_sha_raw = [
        {
            "tag_name": "v0.2.5",
            "name": "v0.2.5",
            "published_at": "2026-11-01T00:00:00Z",
            "prerelease": False,
            "draft": False,
            "html_url": "https://github.com/GDNDZZK/ref/releases/tag/v0.2.5",
            "body": "broken sha release",
            "assets": [
                {
                    "name": "SHA256SUMS",
                    "size": 128,
                    "browser_download_url": "https://example.invalid/broken/SHA256SUMS",
                },
                {
                    "name": "ref-all-v0.2.7-x86_64-unknown-linux-gnu.tar.gz",
                    "size": 1024,
                    "browser_download_url": "https://example.invalid/broken/linux.tar.gz",
                },
            ],
        }
    ]
    try:
        build_metadata(
            broken_sha_raw,
            sha256sums_loader=_flaky_sha_loader,
            generated_at="2026-12-14T12:00:00Z",
        )
    except RuntimeError as err:
        assert "failed to load SHA256SUMS for tag 'v0.2.5'" in str(err)
    else:
        raise AssertionError("expected RuntimeError when SHA256SUMS download fails")

    checks = {name: hashlib.sha256(name.encode()).hexdigest() for name in sorted(rc12_names())}
    text = "".join(f"{digest}  {name}\n" for name, digest in checks.items())
    expected = hashlib.sha256(text.encode()).hexdigest()
    assets = [{"name": name, "state": "uploaded", "size": 1, "digest": "sha256:" + digest}
              for name, digest in {**checks, "SHA256SUMS": expected}.items()]
    rc = dict(tag_name=RC12, name=RC12, prerelease=True, draft=False, assets=assets)
    assert rc12_manifest(rc12_assets([rc]), text, expected) == checks
    idx, details = build_metadata([rc, *sample_raw], lambda _: text)
    check_rc12(idx, details, checks, index1, True)
    check_rc12(dict(idx, latest_all="v0.3.0", latest_stable="v0.3.0"), details, checks, idx, False)
    with tempfile.TemporaryDirectory() as tmp:
        previous = Path(tmp)
        write_metadata(previous, idx, details)
        committed = committed_rc12(previous, idx)
        assert committed == expected
        assert not committed_rc12(previous, index1)
    assert expected_rc12("", expected, publishing=True, reading=True) == expected
    assert expected_rc12(committed, "", publishing=False, reading=True) == expected
    assert expected_rc12(committed, expected, publishing=False, reading=False) == expected

    # A replacement with mutually consistent assets, API digests and SHA256SUMS.
    replaced = dict(checks)
    replaced[assets[0]["name"]] = "b" * 64
    changed_text = canonical_manifest(replaced)
    changed_hash = hashlib.sha256(changed_text.encode()).hexdigest()
    changed_assets = rc12_assets([rc])
    for name, digest in {**replaced, "SHA256SUMS": changed_hash}.items():
        changed_assets[name] = dict(changed_assets[name], digest="sha256:" + digest)
    assert rc12_manifest(changed_assets, changed_text, changed_hash) == replaced
    for reject in (
        lambda: expected_rc12("", "", publishing=True, reading=True),
        lambda: expected_rc12("", expected, publishing=False, reading=True),
        lambda: expected_rc12("", expected, publishing=False, reading=False),
        lambda: expected_rc12(committed, "", publishing=False, reading=False),
        lambda: expected_rc12(committed, changed_hash, publishing=False, reading=False),
        lambda: expected_rc12(committed, changed_hash, publishing=False, reading=True),
        lambda: rc12_manifest(changed_assets, changed_text, committed),
        lambda: rc12_assets([dict(rc, draft=True)]),
        lambda: rc12_assets([dict(rc, prerelease=False)]),
        lambda: rc12_assets([dict(rc, assets=assets[1:])]),
        lambda: rc12_manifest(rc12_assets([rc]), text, "a" * 64),
        lambda: check_rc12(idx, details, checks, dict(index1, latest_stable=None), True),
        lambda: check_rc12(idx, details, {}, index1, True),
    ):
        try:
            reject()
        except RuntimeError:
            continue
        raise AssertionError("accepted invalid rc.12 metadata")

    print("sync-release-meta.py self-test passed.")


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Sync GitHub Releases into static JSON metadata for the release-meta branch."
    )
    parser.add_argument(
        "--output-dir",
        type=Path,
        help="Directory to write index.json and releases/**/*.json into.",
    )
    parser.add_argument(
        "--existing-dir",
        type=Path,
        default=None,
        help="Previous metadata for rc.12 verification and generated_at debounce (default: --output-dir).",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run offline self-tests without making network requests.",
    )
    parser.add_argument("--readback", action="store_true")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        run_self_test()
        return 0

    if args.output_dir is None and not args.readback:
        print("error: --output-dir is required unless --self-test is specified", file=sys.stderr)
        return 2

    token = os.environ.get("GITHUB_TOKEN", "").strip() or None
    repository = os.environ.get("GITHUB_REPOSITORY", "").strip() or DEFAULT_REPOSITORY
    api_url = os.environ.get("GITHUB_API_URL", "").strip() or DEFAULT_API_URL

    raw_releases = fetch_all_releases(api_url=api_url, repository=repository, token=token)
    assets = rc12_assets(raw_releases)
    expected = os.environ.get("RC12_MANIFEST", "")
    require_rc = os.environ.get("PUBLISH_TAG") == RC12
    publishing = require_rc and os.environ.get("GITHUB_EVENT_NAME") == "push"
    previous = args.existing_dir or args.output_dir
    if previous is None:
        raise RuntimeError("readback requires --existing-dir for rc.12 verification")
    index_path = previous / "index.json"
    if assets and not index_path.is_file():
        raise RuntimeError("missing committed release-meta index for rc.12")
    old = json.loads(index_path.read_text(encoding="utf-8")) if index_path.exists() else {"releases": []}
    committed = committed_rc12(previous, old)
    if not assets and (expected or require_rc or committed):
        raise RuntimeError("missing rc.12 release")
    if assets:
        expected = expected_rc12(committed, expected, publishing=publishing, reading=args.readback)
    if args.readback:
        if assets:
            readback(assets, token, expected)
        return 0

    def load(asset: dict) -> str:
        return fetch_sha256sums_for_asset(asset, token)

    index_obj, release_files = build_metadata(raw_releases, sha256sums_loader=load)
    if assets:
        manifest = assets["SHA256SUMS"]
        checks = rc12_manifest(assets, load(manifest), expected)
        check_rc12(index_obj, release_files, checks, old, publishing)
    changed = write_metadata(
        output_dir=args.output_dir,
        index_obj=index_obj,
        release_files=release_files,
        existing_dir=args.existing_dir,
    )
    status = "updated" if changed else "unchanged"
    print(
        f"release-meta {status}: {len(index_obj['releases'])} releases "
        f"(latest_stable={index_obj['latest_stable']}, latest_all={index_obj['latest_all']})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

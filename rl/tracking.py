"""Fail-open W&B experiment tracking and run metadata provenance."""

from __future__ import annotations

import hashlib
import math
import os
import socket
import subprocess
from pathlib import Path
from typing import Any, Literal

import torch

WandbMode = Literal["online", "offline", "disabled"]

DEFAULT_WANDB_PROJECT = "sts-rl"
REPO_ISSUES_URL = "https://github.com/dtonderski/slay-the-spire/issues"


def _git_info(repo_root: Path) -> tuple[str | None, bool | None]:
    try:
        sha = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            timeout=5,
            check=True,
        ).stdout.strip()
        status = subprocess.run(
            ["git", "status", "--porcelain"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            timeout=5,
            check=True,
        ).stdout
        return sha or None, bool(status.strip())
    except Exception:
        return None, None


def derive_wandb_group(issue: int | None, explicit_group: str | None) -> str | None:
    if explicit_group:
        return explicit_group
    if issue is not None:
        return f"issue-{issue}"
    return None


def validation_seeds_sha256(val_seeds: list[str]) -> str:
    payload = "\n".join(val_seeds).encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


def collect_run_metadata(
    *,
    cli_config: dict[str, Any],
    out_dir: Path,
    validation_seeds_path: Path,
    validation_seeds: list[str],
    device: torch.device,
    issue: int | None,
    wandb_project: str,
    wandb_group: str | None,
    repo_root: Path | None = None,
) -> dict[str, Any]:
    root = repo_root if repo_root is not None else Path(__file__).resolve().parents[1]
    git_sha, git_dirty = _git_info(root)
    cuda_name: str | None = None
    if device.type == "cuda" and torch.cuda.is_available():
        cuda_name = torch.cuda.get_device_name(device)

    resolved_out = out_dir.resolve()
    meta: dict[str, Any] = {
        **cli_config,
        "git_sha": git_sha,
        "git_dirty": git_dirty,
        "issue": issue,
        "issue_url": f"{REPO_ISSUES_URL}/{issue}" if issue is not None else None,
        "wandb_project": wandb_project,
        "wandb_group": wandb_group,
        "seeds": {
            "train_seed": cli_config.get("seed"),
            "validation_seeds_path": str(validation_seeds_path.resolve()),
            "validation_seeds_count": len(validation_seeds),
            "validation_seeds_sha256": validation_seeds_sha256(validation_seeds),
        },
        "hardware": {
            "hostname": socket.gethostname(),
            "device": str(device),
            "cuda_device_name": cuda_name,
            "cpu_count": os.cpu_count(),
            "torch_version": torch.__version__,
        },
        "checkpoints": {
            "dir": str(resolved_out),
            "best": str(resolved_out / "best.pt"),
            "latest": str(resolved_out / "latest.pt"),
        },
    }
    return meta


def sanitize_wandb_payload(row: dict[str, Any]) -> dict[str, float | int | bool | str]:
    payload: dict[str, float | int | bool | str] = {}
    for k, v in row.items():
        if k == "kind" or v is None:
            continue
        if isinstance(v, bool):
            payload[k] = v
        elif isinstance(v, int):
            payload[k] = v
        elif isinstance(v, float):
            if math.isfinite(v):
                payload[k] = v
        elif isinstance(v, str):
            payload[k] = v
    if "elapsed_s" in payload and isinstance(payload["elapsed_s"], (int, float)):
        payload["wall_minutes"] = float(payload["elapsed_s"]) / 60.0
    return payload


class WandbTracker:
    """Fail-open W&B logger. Any W&B failure warns and preserves local training."""

    def __init__(
        self,
        *,
        mode: WandbMode,
        project: str,
        name: str,
        group: str | None,
        tags: list[str],
        config: dict[str, Any],
        out_dir: Path,
        run_id: str | None = None,
        resume: str | None = None,
        wandb_module: Any | None = None,
    ) -> None:
        self._run: Any | None = None
        self._group = group
        self._warned_ops: set[str] = set()
        if mode == "disabled":
            return
        try:
            wb = wandb_module
            if wb is None:
                import wandb as wb  # type: ignore[no-redef]
            init_kwargs: dict[str, Any] = {
                "project": project,
                "name": name,
                "group": group,
                "tags": tags,
                "config": config,
                "dir": str(out_dir),
                "mode": mode,
            }
            if run_id is not None:
                init_kwargs["id"] = run_id
            if resume is not None:
                init_kwargs["resume"] = resume
            self._run = wb.init(**init_kwargs)
        except Exception as exc:
            self._warn_once("init", exc)
            self._run = None

    @property
    def run_id(self) -> str | None:
        return getattr(self._run, "id", None) if self._run is not None else None

    def _warn_once(self, op: str, exc: Exception) -> None:
        if op not in self._warned_ops:
            self._warned_ops.add(op)
            print(
                f"[WARN wandb] {op} failed (continuing with local logs only): {type(exc).__name__}: {exc}",
                flush=True,
            )

    @property
    def active(self) -> bool:
        return self._run is not None

    @property
    def run_url(self) -> str | None:
        if self._run is None:
            return None
        try:
            url = getattr(self._run, "url", None)
            return str(url) if url else None
        except Exception:
            return None

    @property
    def group_url(self) -> str | None:
        url = self.run_url
        if not url or not self._group:
            return None
        marker = "/runs/"
        if marker in url:
            return f"{url.split(marker, 1)[0]}/groups/{self._group}"
        return None

    def log(self, row: dict[str, Any], *, step: int | None = None) -> None:
        if self._run is None:
            return
        payload = sanitize_wandb_payload(row)
        if not payload:
            return
        try:
            if step is not None:
                self._run.log(payload, step=step)
            else:
                self._run.log(payload)
        except Exception as exc:
            self._warn_once("log", exc)

    def update_summary(self, values: dict[str, Any]) -> None:
        if self._run is None:
            return
        payload = sanitize_wandb_payload(values)
        if not payload:
            return
        try:
            for k, v in payload.items():
                self._run.summary[k] = v
        except Exception as exc:
            self._warn_once("summary", exc)

    def finish(self) -> None:
        if self._run is None:
            return
        run = self._run
        self._run = None
        try:
            run.finish()
        except Exception as exc:
            self._warn_once("finish", exc)

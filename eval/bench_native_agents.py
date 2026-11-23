#!/usr/bin/env python3
"""Compare native read-only agent search with Cortana over a pinned public sample."""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path
from time import perf_counter

from run_adea_retrieval import MANIFEST, materialize, read_blob

CLAUDE_MODEL = "claude-sonnet-5-5"
CODEX_MODEL = "gpt-6.2-sol"
HISTORICAL_FIX = "9912e18cade2f3a4e640ebdf86b6767d5d32e754"
CI_SCRIPT = "apps/desktop/shell/scripts/packaged-terminal-smoke.ts"
TASKS = {
    "symbol": {
        "prompt": "Where is terminal input authority constructed, and what is the factory name?",
        "paths": ["adea/apps/desktop/shell/src/dev-runtime/terminal/input-authority.ts"],
        "facts": ["createInputAuthority"],
    },
    "cross-repo": {
        "prompt": (
            "Find the Adea desktop code for preparing Windows terminal launch credentials and "
            "the Control Plane policy that authorizes hosted Pi credential leases. Name the policy class."
        ),
        "paths": [
            "adea/apps/desktop/shell/src/dev-runtime/terminal/launch-credential-windows.ts",
            "control-plane/apps/local-control-plane/src/pi-host/hosted/credential-lease-policy.ts",
        ],
        "facts": ["HostedPiCredentialLeasePolicy"],
    },
    "adr": {
        "prompt": (
            "Which decision addresses preserving native harness configuration? "
            "Does connecting an external harness silently rewrite native authentication or skills?"
        ),
        "paths": [
            "docs/src/content/docs/decisions/adea/adr-007-preserve-native-harness-configuration.md"
        ],
        "facts": ["ADR[- ]?007", r"(?i)\b(no|not|never)\b", r"(?i)auth", r"(?i)skills"],
    },
    "history": {
        "prompt": (
            "The sampled change history mentions fixing GitButler session branches and worktree "
            "folders after !53. Which commit did that? Give at least its first eight hex characters."
        ),
        "paths": ["adea/_benchmark/change-history.txt"],
        "facts": [HISTORICAL_FIX[:8]],
    },
    "ci-error": {
        "prompt": (
            "CI reported 'the terminal has no process to kill'. Which smoke script emits it, "
            "and which value was absent at that point?"
        ),
        "paths": [f"adea/{CI_SCRIPT}"],
        "facts": ["pidBefore"],
    },
}


def prepare(root: Path, workspace: Path | None, cortana: Path) -> tuple[Path, Path]:
    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    documents = materialize(manifest, workspace)["documents"]
    adea = next(corpus for corpus in manifest["corpora"] if corpus["repository"].endswith("/adea"))
    script = read_blob(
        adea["repository"], adea["project_id"], adea["revision"], CI_SCRIPT, workspace
    )
    # The benchmark's change-history file contains only public commit metadata.
    history = {
        **script,
        "source_id": "adea-ai/ade/adea:_benchmark/change-history.txt",
        "title": "_benchmark/change-history.txt",
        "uri": f"https://gitlab.com/adea-ai/ade/adea/-/commit/{HISTORICAL_FIX}",
        "metadata": {},
        "content": (
            f"{HISTORICAL_FIX}\tfeat(gitbutler): polish after !53, session-branch fixes, "
            "Usage opt-out and worktree folder fixes\n"
            "d645bba182fcb344d4c5f990ba187d6c4571d3f4\t"
            "fix: review-sweep follow-ups for merged MRs (2026-11-10)\n"
        ),
    }
    documents.extend([script, history])
    corpus = root / "corpus"
    for document in documents:
        path = corpus / document["source"] / document["title"]
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(document["content"], encoding="utf-8")

    config = root / "cortana.toml"
    source_config = [
        f"data_dir = {json.dumps(str(root / 'data'))}\n",
        "[query]\nreranker_enabled = true\n",
    ]
    for source in sorted({document["source"] for document in documents}):
        source_config.append(
            f'[[sources]]\nname = "{source}"\nkind = "filesystem"\n'
            f"enabled = true\nroot = {json.dumps(str(corpus / source))}\n"
        )
    config.write_text("\n".join(source_config), encoding="utf-8")
    records = "\n".join(json.dumps(document) for document in documents) + "\n"
    subprocess.run(
        [cortana, "--offline", "--config", config, "ingest", "-"],
        input=records,
        text=True,
        capture_output=True,
        check=True,
        timeout=60,
    )
    return corpus, config


def commands(cortana: Path, config: Path, enabled: bool) -> dict[str, list[str]]:
    mcp = ["--offline", "--config", str(config), "mcp"]
    claude = [
        "claude",
        "-p",
        "--restricted",
        "--strict-mcp-config",
        "--setting-sources",
        "",
        "--no-session-persistence",
        "--tools",
        "Read,Glob,Grep",
        "--permission-mode",
        "dontAsk",
        "--max-turns",
        "10",
        "--model",
        CLAUDE_MODEL,
        "--effort",
        "medium",
        "--output-format",
        "stream-json",
        "--verbose",
    ]
    codex = [
        "codex",
        "exec",
        "--ignore-user-config",
        "--ignore-rules",
        "--ephemeral",
        "--skip-git-repo-check",
        "--sandbox",
        "read-only",
        "-c",
        'approval_policy="never"',
        "-c",
        'model_reasoning_effort="medium"',
        "-c",
        'web_search="disabled"',
        "-m",
        CODEX_MODEL,
        "--json",
    ]
    if enabled:
        claude.extend(
            [
                "--mcp-config",
                json.dumps({"mcpServers": {"cortana": {"command": str(cortana), "args": mcp}}}),
                "--allowed-tools",
                "mcp__cortana__search",
            ]
        )
        codex.extend(
            [
                "-c",
                f"mcp_servers.cortana.command={json.dumps(str(cortana))}",
                "-c",
                f"mcp_servers.cortana.args={json.dumps(mcp)}",
                "-c",
                'mcp_servers.cortana.enabled_tools=["search"]',
            ]
        )
    return {"claude": claude, "codex": codex}


def run(agent: str, command: list[str], corpus: Path, task: dict, enabled: bool) -> dict:
    instruction = (
        "Use only the supplied public files in the current directory. Do not modify files. "
        "Give a short answer and cite every relevant file using relative paths. "
    )
    if enabled:
        instruction += "Start with the Cortana search tool and set its limit to 5. Then read files to verify as needed. "
    started = perf_counter()
    try:
        result = subprocess.run(
            [*command, "--", instruction + task["prompt"]],
            cwd=corpus,
            stdin=subprocess.DEVNULL,
            text=True,
            encoding="utf-8",
            capture_output=True,
            timeout=150,
        )
    except subprocess.TimeoutExpired:
        return {"passed": False, "error": "timeout", "wall_seconds": perf_counter() - started}
    wall = round(perf_counter() - started, 3)
    events = [json.loads(line) for line in result.stdout.splitlines() if line.startswith("{")]
    if agent == "claude":
        final = next((event for event in events if event["type"] == "result"), {})
        calls = [
            block["name"]
            for event in events
            if event["type"] == "assistant"
            for block in event["message"]["content"]
            if block["type"] == "tool_use"
        ]
        answer = final.get("result", "")
        usage = final.get("usage", {})
        cached = usage.get("cache_read_input_tokens", 0)
        input_tokens = (
            usage.get("input_tokens", 0) + cached + usage.get("cache_creation_input_tokens", 0)
        )
        model = next(
            (event.get("model", "") for event in events if event.get("subtype") == "init"),
            "",
        )
    else:
        final = next((event for event in events if event["type"] == "turn.completed"), {})
        items = [event["item"] for event in events if event["type"] == "item.completed"]
        calls = [
            "cortana" if item["type"] == "mcp_tool_call" else "command"
            for item in items
            if item["type"] in {"mcp_tool_call", "command_execution"}
        ]
        answer = next(
            (item["text"] for item in reversed(items) if item["type"] == "agent_message"), ""
        )
        usage = final.get("usage", {})
        cached = usage.get("cached_input_tokens", 0)
        input_tokens = usage.get("input_tokens", 0)
        model = CODEX_MODEL
    output = usage.get("output_tokens", 0)
    misses = [
        required
        for required in [*map(re.escape, task["paths"]), *task["facts"]]
        if not re.search(required, answer)
    ]
    mcp_calls = sum(call.startswith(("cortana", "mcp__cortana__")) for call in calls)
    return {
        "passed": result.returncode == 0
        and bool(usage)
        and not misses
        and (not enabled or mcp_calls > 0),
        "model": model,
        "exit_status": result.returncode,
        "missing_checks": misses,
        "wall_seconds": wall,
        "input_tokens": input_tokens,
        "cached_input_tokens": cached,
        "output_tokens": output,
        "tokens": input_tokens + output,
        "tool_calls": len(calls),
        "cortana_calls": mcp_calls,
        "tool_names": calls,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cortana", type=Path, default=Path("target/debug/cortana"))
    parser.add_argument("--workspace", type=Path, help="use pinned local Git objects")
    parser.add_argument("--task", choices=TASKS, help="run one task as a setup check")
    parser.add_argument("--output", type=Path, required=True)
    arguments = parser.parse_args()
    cortana = arguments.cortana.resolve(strict=True)
    with (
        arguments.output.open("x", encoding="utf-8") as output,
        tempfile.TemporaryDirectory(prefix="cortana-native-bench-") as directory,
    ):
        corpus, config = prepare(Path(directory), arguments.workspace, cortana)
        versions = {
            agent: subprocess.check_output([agent, "--version"], text=True).strip()
            for agent in ("claude", "codex")
        }
        runs = []
        selected = [arguments.task] if arguments.task else list(TASKS)
        for index, task_name in enumerate(selected):
            for enabled in (bool(index % 2), not bool(index % 2)):
                for agent, command in commands(cortana, config, enabled).items():
                    result = run(agent, command, corpus, TASKS[task_name], enabled)
                    row = {"task": task_name, "agent": agent, "cortana": enabled, **result}
                    runs.append(row)
                    print(
                        f"{task_name} {agent} cortana={enabled} passed={result['passed']}",
                        file=sys.stderr,
                        flush=True,
                    )
        json.dump({"versions": versions, "runs": runs}, output, indent=2)
        output.write("\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

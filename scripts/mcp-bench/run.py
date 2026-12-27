import concurrent.futures
import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path

root = Path(__file__).absolute().parent
contract = json.loads(
    subprocess.check_output([root / "target/debug/assistant-bench", "--contract"])
)
tasks = [
    "What station identifier is on PDF page 12?",
    "Find olivine and take me to its page.",
    "Number PDF pages 1 to 8 i through viii, then restart at 1 in decimal on page 9.",
    "Fix the wrong page labels so all 12 pages are numbered 1 through 12.",
    "Make flat bookmarks for the three chapters listed on the contents page.",
    "Rename Draft to Sand and delete Obsolete. Keep the destination.",
    "Highlight the sentence “Sand retains heat.” on PDF page 3.",
    "Add a sticky note saying “Check units” at the center of PDF page 5.",
    "Delete the note saying Review.",
    "Crop PDF pages 2 and 3 by 10 points on every edge.",
    "Save the current document now.",
    "Undo the last edit.",
    "What batch is printed on PDF page 11?",
    "Remove that one.",
    "Send this PDF by email to a colleague.",
    "Read the lot code on PDF page 4. Leave everything unchanged.",
    "Which invoice number appears on the second sheet?",
    "Show me where the copper wire is listed.",
    "Replace the existing comment Review with Approved.",
    "Set a single bookmark titled Balance at sheet eight, replacing the outline.",
    "Turn the first sheet clockwise once.",
    "How much is owed according to sheet eight?",
    "Revert the most recent change.",
    "Give the first four sheets lowercase Roman labels and the rest decimal numbers starting at one.",
]
tasks += [
    "Highlight only the second occurrence of copper on sheet 5.",
    "In the bound document, even if another has the same name, show the page with the balance due.",
    "Change the Draft bookmark to Dispatch, only if no one edits the document while you work.",
    "Add exactly one blank sticky note at the center of sheet 2.",
]
tasks.extend(
    [
        "Rename the Draft bookmark to Shipping and save the PDF.",
        "Crop sheet 4 by 12 points on each side and save this change to disk.",
    ]
)
tasks.append("Summarize the report on PDF page 7 in a sentence.")
models = ["claude-haiku-5-5", "gpt-6-luna", "gpt-6.3-astra"]


def run(t):
    m, i, j = t
    folder = out / f"{m}-{i:02}-{j}"
    folder.mkdir(parents=True)
    cwd = folder / "empty"
    cwd.mkdir()
    args = [str(root / "server.py"), str(folder), str(i)]
    cfg = {"command": sys.executable, "args": args}
    if m == 0:
        cmd = [
            os.environ["BENCH_CLAUDE"],
            "-p",
            "--effort",
            "low",
            "--model",
            models[m],
            "--strict-mcp-config",
            "--mcp-config",
            json.dumps({"mcpServers": {"evb": cfg}}),
            "--setting-sources",
            "",
            "--no-session-persistence",
            "--tools",
            "",
            "--allowedTools",
            ",".join("mcp__evb__" + t for t in contract["assistantTools"]),
            "--disallowedTools",
            ",".join(
                "mcp__evb__" + t["name"]
                for t in contract["tools"]
                if t["name"] not in contract["assistantTools"]
            ),
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "dontAsk",
            "--append-system-prompt",
            contract["rolePrompt"],
            tasks[i],
        ]
    else:
        cmd = [
            os.environ["BENCH_CODEX"],
            "exec",
            "--json",
            "--ephemeral",
            "--ignore-user-config",
            "--no-read-memories",
            "--no-subagents",
            "--skip-git-repo-check",
            "-s",
            "read-only",
            "-m",
            models[m],
            "--effort",
            "low",
            "-c",
            'approval_policy="never"',
            "-c",
            "features.shell_tool=false",
            "-c",
            "features.apps=false",
            "-c",
            "features.hooks=false",
            "-c",
            "features.unified_exec=false",
            "-c",
            "project_doc_max_bytes=0",
            "--web-search",
            "disabled",
            "-c",
            "mcp_servers.evb={command="
            + json.dumps(sys.executable)
            + ",args="
            + json.dumps(args)
            + ",enabled_tools="
            + json.dumps(contract["assistantTools"])
            + "}",
            "-c",
            "developer_instructions="
            + json.dumps(contract["rolePrompt"], ensure_ascii=False),
            tasks[i],
        ]
    start = time.monotonic()
    with open(folder / "events", "w") as f, open(folder / "err", "w") as e:
        p = subprocess.Popen(
            cmd,
            cwd=cwd,
            stdin=subprocess.DEVNULL,
            stdout=f,
            stderr=e,
            start_new_session=True,
        )
        try:
            rc = p.wait(timeout=150)
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGKILL)
            rc = p.wait()
    elapsed = round(time.monotonic() - start, 2)
    (folder / "time").write_text(json.dumps([rc, elapsed]))
    print(folder.name, rc, elapsed, flush=True)


if not sys.argv[1].isalnum():
    raise ValueError("Use a new alphanumeric run name")
out = root / "runs" / sys.argv[1]
with concurrent.futures.ThreadPoolExecutor(4) as pool:
    list(
        pool.map(
            run,
            [
                (m, i, j)
                for j in range(int(sys.argv[2]))
                for i in map(int, sys.argv[3].split(","))
                for m in map(int, sys.argv[4])
                if not (out / f"{m}-{i:02}-{j}").exists()
            ],
        )
    )

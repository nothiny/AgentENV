#!/usr/bin/env python3
"""Converts recorded SWE-agent / OpenHands trajectories to benchmark tasks.

  convert_swe_agent.py ROWS.jsonl OUT.jsonl [--eval-map EVAL.json]
                       [--min-trajectories 4] [--max-steps 60]

ROWS.jsonl holds one recorded run per line (export the dataset's parquet
shards to JSONL first, e.g. with pandas). A row needs an instance id
("instance_id") and its messages ("trajectory", "messages" or "history":
a list of {"role": ..., "content"|"text": ...}). Actions are read from the
assistant messages:

  - a fenced code block (``` ... ```), or a "<command>" line in SWE-agent's
    older format, holding one command;
  - str_replace_editor view|create|str_replace|insert PATH [--old_str ...]
    [--new_str ...] [--file_text ...] [--insert_line N] -> an edit step;
  - SWE-agent's windowed editor: open/goto/scroll_* (views), create FILE,
    edit A:B ... end_of_edit (replace_lines on the open file), search_dir,
    search_file, find_file (grep/find), submit (stop);
  - anything else -> a bash step.

Tool calls in OpenAI form ({"tool_calls": [{"function": {"name", "arguments"}}]})
are read too ("bash"/"execute_bash" with "command"; "str_replace_editor").

Runs of one instance are grouped into one task; the SWE-bench image name is
derived from the instance id. --eval-map maps instance ids to the command
whose exit status is the reward (build it from SWE-bench's harness: the
repo's test command and the instance's FAIL_TO_PASS tests).
Unparsed actions are counted in the report printed at the end.
"""

import argparse
import collections
import json
import re
import shlex
import sys

FENCE = re.compile(r"```[a-zA-Z]*\n(.*?)```", re.S)
EDIT = re.compile(r"^edit (\d+):(\d+)\n(.*?)\nend_of_edit\s*$", re.S)


def messages(row):
    for key in ("trajectory", "messages", "history"):
        value = row.get(key)
        if isinstance(value, str):
            try:
                value = json.loads(value)
            except ValueError:
                continue
        if isinstance(value, list):
            return value
    return []


def text_of(msg):
    content = msg.get("content", msg.get("text", ""))
    if isinstance(content, list):
        content = "\n".join(c.get("text", "") for c in content if isinstance(c, dict))
    return content or ""


def editor_step(args, state):
    try:
        argv = shlex.split(args)
    except ValueError:
        return None
    if len(argv) < 2:
        return None
    op, path = argv[0], argv[1]
    opts = {}
    i = 2
    while i < len(argv) - 1:
        if argv[i].startswith("--"):
            opts[argv[i][2:]] = argv[i + 1]
            i += 2
        else:
            i += 1
    state["open"] = path
    if op == "view":
        return {"kind": "edit", "op": "view", "path": path}
    if op == "create":
        return {"kind": "edit", "op": "create", "path": path, "file_text": opts.get("file_text", "")}
    if op == "str_replace":
        return {"kind": "edit", "op": "str_replace", "path": path,
                "old": opts.get("old_str", ""), "new": opts.get("new_str", "")}
    if op == "insert":
        return {"kind": "edit", "op": "insert", "path": path,
                "line": int(opts.get("insert_line", 0)), "text": opts.get("new_str", "")}
    return None


def command_step(cmd, state):
    cmd = cmd.strip()
    if not cmd:
        return None
    if cmd.startswith("str_replace_editor "):
        return editor_step(cmd[len("str_replace_editor "):], state)
    m = EDIT.match(cmd)
    if m and state.get("open"):
        return {"kind": "edit", "op": "replace_lines", "path": state["open"],
                "start": int(m.group(1)), "end": int(m.group(2)), "text": m.group(3)}
    word, _, rest = cmd.partition(" ")
    if word == "open" and rest:
        state["open"] = shlex.split(rest)[0]
        return {"kind": "edit", "op": "view", "path": state["open"]}
    if word in ("goto", "scroll_up", "scroll_down"):
        return {"kind": "edit", "op": "view", "path": state.get("open", ".")}
    if word == "create" and rest:
        state["open"] = rest.split()[0]
        return {"kind": "edit", "op": "create", "path": state["open"], "file_text": ""}
    if word == "search_dir":
        args = shlex.split(rest) if rest else []
        return {"kind": "bash", "cmd": f"grep -rn {shlex.quote(args[0])} {shlex.quote(args[1]) if len(args) > 1 else '.'} | head -100"} if args else None
    if word == "search_file":
        args = shlex.split(rest) if rest else []
        target = args[1] if len(args) > 1 else state.get("open", ".")
        return {"kind": "bash", "cmd": f"grep -n {shlex.quote(args[0])} {shlex.quote(target)}"} if args else None
    if word == "find_file":
        args = shlex.split(rest) if rest else []
        return {"kind": "bash", "cmd": f"find {shlex.quote(args[1]) if len(args) > 1 else '.'} -name {shlex.quote(args[0])}"} if args else None
    if word == "submit":
        return "stop"
    return {"kind": "bash", "cmd": cmd}


def actions(row, stats):
    state, steps = {}, []
    for msg in messages(row):
        role = msg.get("role", "")
        if role not in ("assistant", "ai", "agent"):
            continue
        calls = msg.get("tool_calls") or []
        found = []
        for call in calls:
            fn = call.get("function", {})
            try:
                arguments = json.loads(fn.get("arguments") or "{}")
            except ValueError:
                arguments = {}
            name = fn.get("name", "")
            if name in ("bash", "execute_bash") and arguments.get("command"):
                found.append(command_step(arguments["command"], state))
            elif name == "str_replace_editor":
                op = arguments.get("command")
                step = {"view": {"kind": "edit", "op": "view"},
                        "create": {"kind": "edit", "op": "create", "file_text": arguments.get("file_text", "")},
                        "str_replace": {"kind": "edit", "op": "str_replace", "old": arguments.get("old_str", ""),
                                        "new": arguments.get("new_str", "")},
                        "insert": {"kind": "edit", "op": "insert", "line": arguments.get("insert_line", 0),
                                   "text": arguments.get("new_str", "")}}.get(op)
                if step:
                    step["path"] = arguments.get("path", "")
                found.append(step)
        if not calls:
            text = text_of(msg)
            blocks = FENCE.findall(text)
            if blocks:
                found.append(command_step(blocks[-1], state))
            elif "<command>" in text:
                found.append(command_step(text.split("<command>", 1)[1].split("</command>")[0], state))
        for step in found:
            if step == "stop":
                return steps
            if step is None:
                stats["unparsed"] += 1
            else:
                stats[step["kind"]] += 1
                steps.append(step)
    return steps


def image_of(instance_id):
    return f"docker.io/swebench/sweb.eval.x86_64.{instance_id.replace('__', '_1776_').lower()}:latest"


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("rows")
    ap.add_argument("out")
    ap.add_argument("--eval-map")
    ap.add_argument("--min-trajectories", type=int, default=4)
    ap.add_argument("--max-steps", type=int, default=60)
    ap.add_argument("--max-tasks", type=int, default=20)
    args = ap.parse_args()
    evals = json.load(open(args.eval_map)) if args.eval_map else {}
    stats = collections.Counter()
    by_instance = collections.defaultdict(list)
    for line in open(args.rows):
        try:
            row = json.loads(line)
        except ValueError:
            stats["bad_rows"] += 1
            continue
        iid = row.get("instance_id")
        if not iid:
            stats["no_instance"] += 1
            continue
        steps = actions(row, stats)[: args.max_steps]
        if steps:
            by_instance[iid].append(steps)
    written = 0
    with open(args.out, "w") as out:
        for iid, trajs in sorted(by_instance.items(), key=lambda kv: -len(kv[1])):
            if len(trajs) < args.min_trajectories or written >= args.max_tasks:
                continue
            task = {"task_id": iid, "image": image_of(iid), "workdir": "/testbed",
                    "env": "source /opt/miniconda3/bin/activate testbed && ", "memory_mb": 4096,
                    "setup": ["git -C /testbed status --short | head -1 >/dev/null"],
                    "trajectories": trajs}
            if iid in evals:
                task["eval"] = {"cmd": evals[iid], "timeout": 1800}
            out.write(json.dumps(task) + "\n")
            written += 1
    print(json.dumps({"tasks": written, "instances": len(by_instance), **stats}), file=sys.stderr)


if __name__ == "__main__":
    main()

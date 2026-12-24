"""Collect one HumanEval completion per task and model. Never execute replies."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import gzip
import hashlib
import json
import os
from pathlib import Path
import textwrap
from urllib.request import Request, urlopen


def complete(job):
    task_id, prompt, model = job
    body = dict(
        model=model,
        temperature=0,
        max_tokens=2048,
        thinking={"type": "disabled"},
        messages=[
            {
                "role": "user",
                "content": "Complete the last Python function. Return only its indented function body, without the signature, Markdown or explanations.\n"
                + prompt,
            }
        ],
    )
    request = Request(
        "https://api.z.ai/api/coding/paas/v4/chat/completions",
        data=json.dumps(body).encode(),
        headers={
            "Authorization": "Bearer " + os.environ["ZAI_API_KEY"],
            "Content-Type": "application/json",
        },
    )
    with urlopen(request, timeout=90) as response:
        data = json.load(response)
    choice = data["choices"][0]
    text = choice["message"]["content"] or ""
    if text.strip().startswith("```") and text.strip().endswith("```"):
        text = "\n".join(text.strip().splitlines()[1:-1])
    return dict(
        task_id=task_id,
        model=model,
        reported_model=data["model"],
        finish=choice["finish_reason"],
        usage=data.get("usage"),
        completion=textwrap.indent(textwrap.dedent(text).strip("\n"), "    ") + "\n",
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dataset", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument(
        "--live",
        required=True,
        action="store_true",
        help="use Z.AI coding quota for 328 requests",
    )
    args = parser.parse_args()
    raw = args.dataset.read_bytes()
    if (
        hashlib.sha256(raw).hexdigest()
        != "b796127e635a67f93fb35c04f4cb03cf06f38c8072ee7cee8833d7bee06979ef"
    ):
        parser.error("expected OpenAI HumanEval.jsonl.gz")
    tasks = [json.loads(line) for line in gzip.decompress(raw).splitlines()]
    done = set()
    if args.output.exists():
        for line in args.output.read_text().splitlines():
            row = json.loads(line)
            done.add((row["task_id"], row["model"]))
    jobs = [
        (t["task_id"], t["prompt"], model)
        for t in tasks
        for model in ("glm-5.3", "glm-5.3-flash")
        if (t["task_id"], model) not in done
    ]
    with args.output.open("a") as out, ThreadPoolExecutor(3) as pool:
        for i in range(0, len(jobs), 6):
            batch = [pool.submit(complete, job) for job in jobs[i : i + 6]]
            errors = []
            for f in batch:
                try:
                    row = f.result()
                except Exception as e:
                    errors.append(str(e))
                    continue
                print(json.dumps(row), file=out, flush=True)
            print(f"{len(done)+i+len(batch)-len(errors)}/328 collected", flush=True)
            if errors:
                raise SystemExit(errors)


if __name__ == "__main__":
    main()

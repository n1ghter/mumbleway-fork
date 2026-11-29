#!/usr/bin/env python3
"""Snapshot of our PRs and issues in zavitax/mumbleway, for sessions that cannot
reach the upstream API. Writes state.json (full) and STATE.md (digest: one line
per PR, then every owner/reviewer comment that is new since the previous run).

    upstream_mirror.py <prev_state.json|-> <out_dir>
"""
import json, os, sys, urllib.request

UP = os.environ.get("UPSTREAM", "zavitax/mumbleway")
ME = set(os.environ.get("AUTHORS", "n1ghter,trvkn").split(","))
TOKEN = os.environ.get("GH_TOKEN", "")

def api(path):
    out, url = [], f"https://api.github.com/repos/{UP}/{path}"
    while url:
        req = urllib.request.Request(url, headers={"Accept": "application/vnd.github+json",
                                                   **({"Authorization": f"Bearer {TOKEN}"} if TOKEN else {})})
        with urllib.request.urlopen(req, timeout=30) as r:
            data = json.load(r)
            link = r.headers.get("Link", "")
        if isinstance(data, dict):
            return data
        out += data
        url = next((p.split(";")[0].strip("<> ") for p in link.split(",") if 'rel="next"' in p), None)
    return out

prev = {}
if sys.argv[1] != "-" and os.path.exists(sys.argv[1]):
    prev = json.load(open(sys.argv[1]))
outdir = sys.argv[2]
seen = {c for p in prev.get("prs", {}).values() for c in p.get("comment_ids", [])}

prs = {}
for p in api("pulls?state=all&sort=updated&direction=desc&per_page=100"):
    if p["user"]["login"] not in ME:
        continue
    n = str(p["number"]); old = prev.get("prs", {}).get(n, {})
    rec = {"title": p["title"], "state": "merged" if p.get("merged_at") else p["state"],
           "branch": p["head"]["ref"], "updated": p["updated_at"], "head": p["head"]["sha"][:7]}
    if old.get("updated") == p["updated_at"] and p["state"] != "open":
        prs[n] = old; continue
    if p["state"] == "open":
        d = api(f"pulls/{n}")
        rec["mergeable"] = d.get("mergeable_state")  # clean|dirty|blocked|unstable|unknown
    comments = []
    for r in api(f"pulls/{n}/reviews?per_page=100"):
        if r.get("body"):
            comments.append(("review", r["id"], r["user"]["login"], r.get("submitted_at", ""), r["state"], r["body"]))
    for c in api(f"pulls/{n}/comments?per_page=100"):
        comments.append(("inline", c["id"], c["user"]["login"], c["created_at"], f'{c["path"]}:{c.get("line") or c.get("original_line")}', c["body"]))
    for c in api(f"issues/{n}/comments?per_page=100"):
        comments.append(("comment", c["id"], c["user"]["login"], c["created_at"], "", c["body"]))
    rec["comment_ids"] = sorted(c[1] for c in comments)
    rec["new"] = [dict(zip(("kind", "id", "author", "at", "where", "body"), c))
                  for c in sorted(comments, key=lambda c: c[3]) if c[1] not in seen and c[2] not in ME]
    prs[n] = rec

issues = {}
for who in sorted(ME):
    for i in api(f"issues?state=all&creator={who}&per_page=100"):
        if "pull_request" not in i:
            issues[str(i["number"])] = {"title": i["title"], "state": i["state"], "comments": i["comments"],
                                        "updated": i["updated_at"], "author": who}

state = {"prs": prs, "issues": issues}
json.dump(state, open(os.path.join(outdir, "state.json"), "w"), indent=1, ensure_ascii=False, sort_keys=True)

L = ["# Upstream state (generated, do not edit)", "", "| PR | state | merge | head | branch | title |", "|---|---|---|---|---|---|"]
for n, p in sorted(prs.items(), key=lambda kv: -int(kv[0])):
    if p["state"] == "open" or p.get("new"):
        L.append(f'| #{n} | {p["state"]} | {p.get("mergeable", "")} | {p["head"]} | `{p["branch"]}` | {p["title"]} |')
done = [f'#{n}' for n, p in sorted(prs.items(), key=lambda kv: int(kv[0])) if p["state"] != "open" and not p.get("new")]
L += ["", "Closed/merged: " + ", ".join(done), "", "## New comments since previous snapshot", ""]
for n, p in sorted(prs.items(), key=lambda kv: int(kv[0])):
    for c in p.get("new", []):
        L += [f'### #{n} {c["kind"]} {c["where"]} by {c["author"]} at {c["at"]}', "", c["body"].strip(), ""]
L += ["## Issues", ""] + [f'- #{n} {i["state"]} ({i["comments"]} comments, {i["author"]}): {i["title"]}'
                          for n, i in sorted(issues.items(), key=lambda kv: -int(kv[0])) if i["state"] == "open"]
open(os.path.join(outdir, "STATE.md"), "w").write("\n".join(L) + "\n")

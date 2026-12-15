#!/usr/bin/env python3
"""Test fixture: an `app` plugin. Its page lists two fake sessions; Restart and Stop are operator
actions that only record who posted them (in the plugin's store) and redirect back."""
import json

import rita_sdk as rita

v = rita.view
SESSIONS = [("scratch", "1a2b"), ("docs", "3c4d")]


@rita.action("page")
def page(args):
    done = rita.api.store_get("done") or []
    rows = []
    for name, sid in SESSIONS:
        state = "restarted" if any(d["id"] == sid for d in done) else "running"
        rows.append(v.row([name, v.status(state, "ok"), sid],
                          [v.action("Restart", "restart", {"id": sid}), v.action("Stop", "stop", {"id": sid}, style="stop")]))
    return v.page("Sessions", [
        v.notice(f"{len(SESSIONS)} sessions; {len(done)} actions posted"),
        v.table(["Name", "State", "Id"], rows),
        # What the page was asked with, so the scenario can see the token is never in it.
        v.code(json.dumps(args, sort_keys=True)),
        v.list([f"{d['action']} {d['id']} by {d['by']}" for d in done]),
    ], refresh_s=15)


def record(action, args):
    done = rita.api.store_get("done") or []
    done.append({"action": action, "id": args.get("id", ""), "by": args["operator"]["login"], "keys": sorted(args)})
    rita.api.store_put("done", done)
    return v.redirect("/x/app-demo/sessions", notice=f"{action} {args.get('id', '')}: done")


@rita.action("restart")
def restart(args):
    return record("restart", args)


@rita.action("stop")
def stop(args):
    return record("stop", args)


@rita.action("peek")
def peek(args):
    return {"peeked": True}


if __name__ == "__main__":
    rita.run()

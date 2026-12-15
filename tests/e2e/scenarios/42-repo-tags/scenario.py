"""Asks know the repository they run in, and a rule can be scoped to tags.

A call carries the tags of the targets it names and of the `owner/repo` of the git `origin` around
its working directory. A rule with `"tags": [...]` applies only to a call that carries one of
them: the same `gh issue create` is refused in an InspectionGo checkout, or with `-R InspectionGo/...`
from anywhere, and is nothing at all in a HavenSandbox checkout. In warn-only mode the rule that
does not apply warns about nothing."""
from harness import context_of, decision_of

TARGETS = """
[targets.github-inspectiongo]
tags = ["igo-org"]
match = ["InspectionGo"]

[targets.github-havensandbox]
tags = ["havensandbox"]
match = ["HavenSandbox"]
"""


def rule(tags):
    r = {"id": "no-github-issue", "tool": "^Bash$", "field": "argv", "pattern": "^gh issue create\\b", "decision": "deny",
         "grant": "github-issue", "reason": "iGo tickets live in Airtable, not GitHub Issues."}
    return dict(r, tags=tags) if tags else r


def checkout(t, name, url):
    d = t.dir / name
    (d / ".git").mkdir(parents=True)
    (d / ".git" / "config").write_text(f'[core]\n\tbare = false\n[remote "origin"]\n\turl = {url}\n')
    (d / "lib").mkdir()
    return d


def gh(t, cwd, extra=""):
    call = {"tool_name": "Bash", "tool_input": {"command": f"gh issue create -t bug{extra}"}, "cwd": str(cwd)}
    return t.hook("pre_tool", call)


def check(t, tags):
    igo = checkout(t, "home_binder_ex", "git@github.com:InspectionGo/home_binder_ex.git")
    sandbox = checkout(t, "haven-funnel", "https://github.com/HavenSandbox/haven-funnel.git")
    elsewhere = t.dir / "scratch"
    elsewhere.mkdir()
    t.profile(TARGETS, policy={"tickets.json": [rule(tags)]})
    t.up()

    # Enforced: refused in the InspectionGo checkout (any depth), with -R InspectionGo from a
    # directory that is no checkout, and from the HavenSandbox checkout when -R names InspectionGo.
    for cwd, extra in [(igo, ""), (igo / "lib", ""), (elsewhere, " -R InspectionGo/home_binder_ex"),
                       (sandbox, " -R InspectionGo/home_binder_ex")]:
        out = gh(t, cwd, extra)
        assert decision_of(out) == "deny" and "Airtable" in out["hookSpecificOutput"]["permissionDecisionReason"], (cwd, out)
    # Not refused where no igo-org tag is carried: the HavenSandbox checkout, -R HavenSandbox, nowhere.
    for cwd, extra in [(sandbox, ""), (elsewhere, " -R HavenSandbox/haven-funnel"), (elsewhere, "")]:
        assert decision_of(gh(t, cwd, extra)) == "allow", (cwd, extra)

    # Warn-only: the InspectionGo call warns, the HavenSandbox call says nothing.
    t.profile(TARGETS + '\n[switches]\nenforcement = "shadow"\n', policy={"tickets.json": [rule(tags)]})
    warned = gh(t, igo)
    assert decision_of(warned) == "allow" and "no-github-issue" in context_of(warned), warned
    quiet = gh(t, sandbox)
    assert decision_of(quiet) == "allow" and "no-github-issue" not in context_of(quiet), quiet


def run(t):
    check(t, ["igo-org"])


def red(t):
    # Seeded failure: the rule is not scoped, so the HavenSandbox checkout is refused too.
    check(t, None)

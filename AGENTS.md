This repository contains GoEvery’s media proxy.

Before exploring the codebase, read `GLOSSARY.md` and the relevant architectural decisions in `docs/adr/`. Use the glossary’s vocabulary and flag any conflicts with those decisions.

## Design principles

**Backward compatibility is not a goal.** This proxy has no active users yet, and we’re still finding the right API. Never let an existing API constrain a better design. Whenever you touch code, ask whether you’d choose the same approach today. If not, replace it outright and update callers, tests, and documentation. Don’t keep aliases, wrappers, or old behavior solely for compatibility.

## Verification

Keep tests beside the code they exercise. Reserve `test/` for shared fixtures and integration tests.

## Git and GitHub

Follow Conventional Commits and use `gh` to manage issues and pull requests. Track specs and tickets in GitHub Issues with native sub-issues and blocking dependencies. During triage, exclude external pull requests and use the canonical role names in `.agents/skills/triage/SKILL.md` as labels.

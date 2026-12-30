GoEvery’s media proxy is a stateless Rust origin for private media in Google Cloud Storage. Target one deployment: Cloud CDN on a global external Application Load Balancer, a serverless NEG, and Cloud Run. The container accepts only cleartext HTTP/2 (`h2c`).

Before exploring the codebase, read `GLOSSARY.md` and the relevant architectural decisions in `docs/adr/`. Use the glossary’s vocabulary and flag any conflicts with those decisions.

## Design principles

**Backward compatibility is not a goal.** Choose the design you’d use today. Replace obsolete APIs outright and update callers, tests, and documentation together.

Finish startup validation and initialization before listening. Cloud Run uses the listening socket as its startup signal.

Authorize each Delivery at the origin independently of Cloud CDN. Keep Signed URLs, credentials, and private media identifiers out of logs and errors.

Keep Raw streaming and Image Transformations independent. Preserve backpressure, bound concurrency, and keep blocking work off async workers. Never substitute a different Representation on failure.

Separate proxy policy from image processing. Isolate libvips behind a safe Rust API, make buffer ownership explicit, and avoid unnecessary copies across the FFI boundary.

## Documentation

Update each affected document in the same change, writing for its audience.

- `README.md` — Keep user-facing setup, public HTTP API, and configuration concise and self-contained. Verify examples, responses, and defaults against the implementation. Label planned behavior explicitly. Don’t link to internal documents.
- `AGENTS.md` — Update when engineering principles, verification practices, or repository workflows change. Keep guidance technical and high-level. Leave implementation details in the code and product requirements in `spec.md`.
- `spec.md` — Maintain the internal Delivery contract. Update it when agreed scope, behavior, constraints, or acceptance criteria change. Flag implementation gaps rather than rewriting requirements to match the code.

## Verification

Keep tests beside the code they exercise. Reserve `test/` for shared fixtures and integration tests.

Check code changes with rustfmt, Clippy, and Cargo tests. Verify release builds after native or build changes. Test Image Transformations with real codecs and compare decoded results. Follow the release criteria in `spec.md`.

Keep routine tests offline. Obtain explicit user approval before testing against live cloud services, then capture reproducible findings in regression tests.

Before implementing media delivery, complete the infrastructure proof of concept in `spec.md`. Manage all PoC infrastructure changes through Terraform in `every-media-proxy-poc`. On any failure, stop and report it without attempting a workaround.

## Git and GitHub

Follow Conventional Commits and use `gh` to manage issues and pull requests. Track specs and tickets in GitHub Issues with native sub-issues and blocking dependencies. During triage, exclude external pull requests and use the canonical role names in `.agents/skills/triage/SKILL.md` as labels.

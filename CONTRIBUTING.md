# Contributing to The OwO Line

Thanks for wanting to make this better. Everything in **The OwO Line** is 100% open source forever, free, local-first, and agent-agnostic - contributions are always welcome.

## Licensing: No CLA (Inbound = Outbound)

We don't ask you to sign a Contributor License Agreement (CLA). By opening a pull request or submitting a patch, you agree that your contribution is licensed under the same open-source license(s) that already govern the files you change in this repository:

- **Inbound = Outbound:** Your contribution enters under the repo's existing license (`Apache-2.0`, `MIT`, or `CERN-OHL-P-2.0` for hardware files in `owo-terminal/hardware/`). You keep your copyright.
- **Optional DCO:** You're welcome to sign off commits with `git commit -s` (`Signed-off-by: Name <email>`) under the [Developer Certificate of Origin](https://developercertificate.org/). It's encouraged, not a hard blocker for small fixes.
- **Trademarks:** Code and hardware designs are open to fork and remix, while product names and logos stay covered by [TRADEMARK.md](TRADEMARK.md).

## Before You Start

- **Clean slate first:** Check open issues and PRs before starting something new. If an existing issue already covers it, comment there so we don't duplicate work.
- **Big changes start as an issue:** Small bug fixes, typos, and test additions can go straight to a PR. For new features, protocol changes, or architectural changes, open an issue first so we agree on scope before writing code.
- **Stay agent-agnostic:** Never hard-code assumptions that lock a feature to one specific AI agent or vendor. Agent-specific hooks belong in clearly labeled adapters or examples.

## How We Write Code

- **Test first (TDD):** Write a failing test that reproduces the bug or defines the behavior, then make it pass. Every PR should keep the full test and lint suite green.
- **Handle every error:** Propagate errors with context or handle them on purpose. No swallowed errors, no bare `except:`, and no `.unwrap()` / `.expect()` in production Rust paths.
- **Keep PRs focused:** One problem or feature per PR. Match the existing style and naming of the repo you're editing.
- **No telemetry, no surprises:** Nothing in The OwO Line phones home, edits a user's agent configs without asking, or injects hidden system prompts.

## Pull Request Checklist

1. Run the repo's local check / test script and confirm everything passes.
2. Add or update tests covering your change.
3. Update docs or README snippets if user-facing behavior, CLI flags, config paths, or env vars changed.
4. Keep the PR description short and concrete: what changed, why, and how you verified it.

## Security Issues

Don't open a public issue for security vulnerabilities. Follow [SECURITY.md](SECURITY.md) instead.

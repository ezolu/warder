# Warder

Warder is source-available under the Functional Source License (`LICENSE.md`, FSL-1.1-MIT) and made to be self-hosted by one organisation. This file is for anyone, person or agent, who changes this repo.

## Build and test

Not written yet: the first commit with code adds the commands to build, run and test Warder here.

## Rules for every change

- Never commit secrets or the files that usually hold them: `.env` (except `.env.example`), `*.pem`, `*.key`, `master.key`. CI scans every push with gitleaks.
- Never commit customer data or screenshots of real accounts.
- Sign off every commit (`git commit -s`) and keep the contributor grant in each pull request (`CONTRIBUTING.md`).
- A security issue is reported privately (`SECURITY.md`), never in an issue or pull request.
- Use the terms of `GLOSSARY.md`. A decision that is hard to reverse is written as an ADR in `docs/adr/`.
- No `CLAUDE.local.md`, and no `.claude/settings.json` that enables plugins: each contributor chooses their own agent's skills.

## Agent skills

### Issue tracker

Issues live in the GitHub issues of `ezolu/warder`. See `docs/agents/issue-tracker.md`.

### Triage labels

The five default triage roles, each label string the same as its name. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `GLOSSARY.md` and `docs/adr/` at the root. See `docs/agents/domain.md`.

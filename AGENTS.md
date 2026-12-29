# my-buddy-matt

Media streaming and recommendation project.

## Agent skills

### Issue tracker

Issues live in this repo's GitHub Issues (`LoomyBunny/my-buddy-matt`), managed with the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Default vocabulary: `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `GLOSSARY.md` and `docs/adr/` at the repo root. See `docs/agents/domain.md`.

### Verification and deployment

- Routine checks must be short and direct, normally **10 seconds or less each**. A longer check requires explicit maintainer approval and a large, direct user or data impact; indirect or duplicative coverage does not justify its runtime.
- Do not run `scripts/persistence_rehearsal.py` as a standard pre-deployment step. Routine development updates follow the direct container-replacement and short-check procedure in `docs/persistence-deployment.md`.
- Reserve deep backup/restore/rollback rehearsals for explicitly approved high-risk schema or persistence changes. Never delete the live DB or volume as a shortcut; mount Music read-only and preserve the old image/container when possible.
- Normal application startup scans are not test gates. Report their state without waiting for them during routine development updates.

## Canonical requirements

Before proposing, reviewing, or implementing any architecture or feature, read `docs/REQUIREMENTS.md`. Check proposals against every section and its Anti-Drift & Kill-Gate Rules; do not invent unrequested constraints or substitute approximations for required capabilities.

## Domain docs

Canonical terminology lives in `GLOSSARY.md` and architectural decisions live in `docs/adr/`. Use the glossary's vocabulary and flag any conflict with an active ADR explicitly.

## Pre-launch clean-slate rule

Shared Galaxies has not launched yet. When a design, schema, or protocol changes, replace it cleanly in place — do not add backwards-compatibility migrations, breaking-change notes, or historical commentary about retired designs in code, SQL, ADRs, or docs. Scratch notes stay untracked under `.scratch/`.

# Agents

## Review

All PRs follow REVIEW_POLICY.md (leaf vs trunk, proof in every PR, independent review, feature gating).

## Runtime proof

For every PR, use [.cursor/skills/verify-prismattyc/SKILL.md](.cursor/skills/verify-prismattyc/SKILL.md) and its feature map to select and record runtime proof. Run `/maintain-verification-skill` when a PR changes how the application builds, runs, or is tested.

## Tests

A test must fail when the behavior it covers breaks. The rejected test patterns and the check for them are in [REVIEW_POLICY.md](REVIEW_POLICY.md) section 6, which is the one place they are listed. See docs/mutation-testing.md for the manual mutation aid on critical crates.

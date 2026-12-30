# Review

## Before a pull request
- Run the project's checks and the tests of what you changed.
- Read your whole diff again, as a stranger would, and fix what you find.
- The description has three short parts: **Testing** (what ran), **Risk** (what could break; name changes to CI, release scripts, permissions or secrets), **How to revert**.

## Findings
- **Important** is a bug this change adds or makes worse; **Nit** is minor; **Pre-existing** was there before and does not block the author.
- Each has a file, a line and a concrete way it fails. Name the kind of bug, so every instance gets fixed.
- Leave out style that a formatter or CI catches.

## Converging
- The first round reviews the whole change, later rounds only what is new. Do not repeat a finding.
- After three rounds, stop: rethink the approach or ask the owner.
- A review holds for the commit it read; a new push needs a new one.
- A bug that got through a review goes into `lessons`, with the check that should have caught it.

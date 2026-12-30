# Code signing policy

**Releases are not signed yet.** This page says how they are made, and how signing will be done.

## How releases are made

- Every release is built from the source in this repository by GitHub ([the build](../.github/workflows/build.yml)), not on somebody's computer. The versions of Rust, of every library and of every step that others wrote are fixed.
- Each release has a file `SHA256SUMS.txt` with the checksums of its files, and names the run that built it.

## Once releases are signed

The plan is to ask for free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org). Windows would then show *SignPath Foundation* as the publisher.

- Only what the build on GitHub made is signed, and only for releases.
- Somebody from the team approves each signature by hand.
- Everybody in the team signs in to GitHub and SignPath with a second factor.

## The team

| Role | Who |
|---|---|
| Writes and reviews code | [Members of LBF-Tools](https://github.com/orgs/LBF-Tools/people) |
| Approves releases | Owners of LBF-Tools |

## Privacy

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it. It talks to the servers you connect to. It looks for a new version or downloads Microsoft's `SqlPackage` only when you ask it to, and switches off the usage data that `SqlPackage` sends by itself.

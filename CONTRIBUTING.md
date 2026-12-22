# Contributing to renew

renew is a free, open-source game engine in Rust, licensed under Apache-2.0. It is young and much
of it is not settled yet. Before you build on a crate, check its maturity:

```sh
cargo run --bin renew -- modules
```

Most of the tree is at `bootstrap`, which means its API can still change at any time. Keep that in
mind when you plan a contribution.

## Issues

Issues are the most useful thing you can send: bug reports, questions about why something works
the way it does, and places where the documentation and the code disagree. The project treats a
document that misdescribes the code as a bug, so reports of that kind get fixed.

A report someone can reproduce is worth several that only describe the problem. Where you can,
include:

- the exact command you ran;
- what happened, and what you expected;
- your platform and `rustc --version`;
- for anything involving the GPU, your adapter and driver version.

If a run printed a state digest, paste it as printed. Simulation runs are reproducible from their
inputs, so a digest that differs from the expected one often identifies the problem on its own.

## Pull requests

Small, focused changes are welcome. For anything larger than a bug fix, open an issue first: the
shape of a crate is usually already decided, and an issue settles the design before you write
code.

Every pull request author must agree to the [Contributor License Agreement](CLA.md), once for all
future contributions. Read it before you write code, because it says what the project may do with
your contribution. [License and the CLA](#license-and-the-cla) below summarises it.

Review is slow: the project has one maintainer.

## What a change needs

Every change in the tree meets these rules:

- **Tests.** A bug fix comes with a test that fails without the fix. New behaviour comes with tests
  for that behaviour.
- **Tests that can fail.** If you cannot say what would break a test, it tests nothing. Break the
  code on purpose and watch the test fail; this also finds tests that pass for the wrong reason.
- **Documentation in the same commit** as the behaviour it describes.
- **Evidence for claims.** "This is faster" needs numbers and the configuration that produced
  them. "This passes" means you ran it and saw the output.
- **No new dependencies without an issue first.** Every third-party crate is a long-term
  commitment, and the runtime accepts only permissively licensed ones.
- **Named refusals for untrusted input.** Anything that parses bytes the engine did not write (an
  asset, a recorded input file, a datagram) comes with one named refusal for each way the input can
  be wrong, a test that provokes each one, and a recorded corpus replayed on every merge.
  [REFUSALS.md](REFUSALS.md) is the list to implement against.
- **No clock and no unseeded randomness in simulation code.** Code that must give the same result
  from the same inputs takes its time and its seed as arguments. Some crates enforce this with
  lints, and the rule applies in every crate.
- **`unsafe` only with a justification.** `unsafe` is denied by default. Where a crate needs it,
  every block carries a comment that explains what makes it sound, and review checks that
  argument.

## Running the checks before you push

The [README](README.md) has build and test instructions. Then run what CI runs:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run --bin renew -- check
```

The [CI workflow](.github/workflows/ci.yml) checks formatting, lints, structure, builds,
tests on Linux, macOS and Windows, coverage, benchmarks, rendering, audio, licences and
advisories. It compares simulation digests across desktop and mobile targets and verifies
that optional crates can be removed. See the pull request for the current required checks,
including the contributor agreement. All required checks must pass before merging.

Line coverage must be 100% of measured lines, apart from a short list of named exemptions, each
with its own reason. A line that cannot be covered needs an exemption entry and a reason; the
threshold does not go down.

## Commit messages

Use [Conventional Commits](https://www.conventionalcommits.org/): `feat(scope): ...`,
`fix(scope): ...`, `docs: ...`, `test: ...`. The subject says what changed and the body says why.
A year later, the reason behind a trade-off is more useful than a list of touched files.

## Crate maturity

| Maturity | What it means for your change |
|---|---|
| `bootstrap` | The API is expected to change. Breaking it is fine. |
| `internal` | Other crates depend on it. Breaking changes need a reason and get closer review. |
| `stable` | The public API is a promise. Breaking it needs a deprecation path. |

`cargo run --bin renew -- modules` prints the current level of every crate, read from the crate's
own manifest. The manifest is the only place maturity is recorded.

## License and the CLA

renew is licensed under the [Apache License, Version 2.0](LICENSE), and every contribution is
distributed under those terms.

Contributors also agree to a [Contributor License Agreement](CLA.md) before their first pull
request is merged. In short:

- **You keep your copyright.** The CLA is a license, not a transfer. You can use your work anywhere
  else, including in a competing project.
- **The project may also offer renew under other terms**, including commercial ones, with your
  contribution included. This is how the project can fund its own maintenance.
- **The open-source version stays.** Section 9 of the agreement commits renew to remaining
  available under an OSI-approved license at no charge. A commercial edition could exist beside it
  and could not replace it, and anything already released stays released, because an Apache-2.0
  grant cannot be revoked.

To agree, fill in one block in your pull request description; the template puts it there. You do
this once, and it covers everything you contribute afterwards.

If you contribute as part of your job, read section 4 of the agreement first: your employer may
need to agree instead of you.

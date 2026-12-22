# Renew Engine benchmarks

The [0.3.0 suite](suite/README.md) measures CPU workloads and checks allocation
counts. Run these commands from the [workspace root](../README.md).

| Goal | Command |
|---|---|
| Check the allocation assertions | `cargo test -p renew-bench --test zero_alloc` |
| Exercise every benchmark once, as in CI | `cargo run -p renew-cli --bin renew -- bench --smoke` |
| Collect timings for one subsystem | `cargo bench -p renew-bench --bench physics` |

The [benchmark sources](suite/benches/) describe each workload. The
[allocation test](suite/tests/zero_alloc.rs) checks the warmed-up kernels
without relying on wall time. Compare timings on the same machine with the
same toolchain and inputs. The [published results](suite/results/) record
the conditions for each run.

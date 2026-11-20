# Testing Guide

This document records the test-quality rules for Sparrow. The goal is not
maximum test count or maximum line coverage; it is a fast, deterministic suite
that protects user-visible behavior and high-risk code paths.

## Principles

1. **Test behavior, not implementation.** A test should fail when the behavior
   promised to a user, caller, protocol peer, or operator changes. It should not
   fail merely because a private helper, variable, or layout implementation was
   refactored. This is the “structure-insensitive” property from Test Desiderata
   and the “don’t tie tests to internals” guidance in the Practical Test Pyramid.
2. **One behavior per test.** A failure should identify a single broken contract.
   Put several examples of the same behavior in one table-driven test; do not
   combine unrelated behaviors in one long test.
3. **Use the lowest layer that can prove the behavior.** Prefer a focused unit
   test for parsing, validation, state transitions, and edge cases. Use an
   integration test when the risk is in wiring: process boundaries, ACP wire
   messages, persistence, PTYs, HTTP, or the complete tool loop.
4. **Test risks, not trivialities.** Tests are most valuable for:
   - security boundaries and approval decisions;
   - data loss, persistence, cancellation, and recovery;
   - protocol compatibility and malformed input;
   - concurrency, ordering, and cleanup;
   - meaningful edge cases and error paths.
5. **Keep tests deterministic and isolated.** No test may depend on test order,
   wall-clock sleeps, live network services, the developer’s home directory, or
   another test’s files. Use temporary directories and explicit fixtures. Use
   paused Tokio time for timeout tests instead of real sleeps.
6. **Prefer readable behavior names and Arrange–Act–Assert.** A reader should
   understand the setup, the action, and the expected outcome without decoding
   private implementation details.
7. **Do not duplicate coverage.** If a lower-level test already proves a parser
   invariant, do not repeat it through a UI test unless the UI wiring itself is
   the risk.
8. **Every bug fix gets a regression test.** Add the smallest test that fails
   before the fix and passes after it. If the bug cannot be reproduced
   deterministically, document why and test the closest deterministic boundary.

## What not to test

The following are usually low-value and should be removed or rewritten:

- trivial getters, setters, constructors, or constant mappings with no logic;
- exact private layout, color, glyph, cursor, or row/column positions when the
  same behavior is already covered by a user-visible assertion;
- implementation details such as “function A calls helper B first”;
- hard-coded serialized shapes or absence of old fields when no compatibility
  behavior depends on them;
- duplicate assertions reached through two different UI entry points;
- tests whose only assertion is that the test fixture itself works;
- slow timing tests that sleep for arbitrary durations;
- tests that require an external service or a developer-specific path unless they
  are explicitly marked as integration tests and hermetic.

## Layers in Sparrow

- **Unit tests** live beside the code under `#[cfg(test)]`. They should cover
  pure logic, parsing, validation, state machines, formatting helpers with
  behavioral contracts, and platform-independent edge cases.
- **Crate-internal integration tests** live under the owning module’s `tests/`
  directory when they need several core modules but not a separate process.
- **Project integration tests** live in top-level `tests/`. They exercise the
  built binary, ACP transport, CLI behavior, persistence, and process cleanup.
  Keep this layer small and high-value; do not move unit-level edge cases here.
- **UI tests** should focus on interaction outcomes: what command is sent, what
  state changes, what the user can see or copy. One or two representative layout
  tests are enough; avoid a pixel-by-pixel specification of every component.

## Review checklist

Before adding a test, ask:

- What user-visible or caller-visible contract does this protect?
- Would a legitimate refactor of the implementation break this test?
- Is there already a test at a lower layer that proves the same thing?
- Does the test fail for one clear reason?
- Is it deterministic, isolated, and reasonably fast?
- Does it use a real behavior boundary rather than private state?

Before deleting a test, ask the inverse:

- Does removing it leave a risky behavior, error path, or regression uncovered?
- Is it duplicated elsewhere?
- Is it only asserting an implementation detail or a removed legacy shape?
- Can it be replaced by a smaller behavioral test?

## References

- [The Rust Programming Language — Test Organization](https://doc.rust-lang.org/book/ch11-03-test-organization.html):
  unit tests focus on modules and private interfaces; integration tests exercise
  the external interface and multiple modules.
- [The Practical Test Pyramid — Martin Fowler](https://martinfowler.com/articles/practical-test-pyramid.html):
  use different granularities, keep high-level tests few, test observable
  behavior, and do not test trivial code.
- [Test Desiderata — Kent Beck](https://testdesiderata.com/):
  tests should be behavioral, structure-insensitive, deterministic, fast,
  readable, specific, and predictive.
- [Just Say No to More End-to-End Tests — Google Testing Blog](https://testing.googleblog.com/2015/04/just-say-no-to-more-end-to-end-tests.html):
  excessive high-level tests are slow and flaky; keep the pyramid shape and
  reserve end-to-end coverage for important user journeys.

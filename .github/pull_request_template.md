## Summary

What does this change do and why?

## Related issues

Closes #

## Type

- [ ] Bug fix
- [ ] Feature
- [ ] Documentation
- [ ] Tests / CI
- [ ] Refactor / cleanup

## Verification

Commands run and their results (host tests, QEMU tests, screenshots):

- [ ] ParsaLang tests (`cargo test --manifest-path lang/Cargo.toml`) if `lang/` changed
- [ ] Host tests (`make test-*-host`) if a host-tested module changed
- [ ] Relevant aarch64/x86_64 QEMU tests
- [ ] `ParsaLang CI` green on this branch

## Checklist

- [ ] No secrets, private keys or tokens committed (demo keys in `tools/` stay public test material)
- [ ] No generated fixtures or screenshots committed (`apps/hello-*`, `apps/licenses/`, `apps/updates/`, `docs/screenshot-*.png`)
- [ ] Docs updated (`README.md`, `ROADMAP.md`, honest limits) when behavior changed
- [ ] Existing tests were not weakened or removed

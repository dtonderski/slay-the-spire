# Slay the Spire Simulator and RL Workspace

The simulator is the foundation for future fair agents. Any agent code under
`rl` may depend on `simulator`. The simulator is standalone.

## Areas

- [`simulator/`](simulator/README.md): Rust simulator, verifier, Python binding,
  trace corpus, collection tools, and support mods.
- [`rl/`](rl/README.md): status of combat and full-run agent development.
- [Project knowledge](docs/README.md): navigation to canonical contracts,
  workflows, durable findings, research proposals, and project history.
- [GitHub Issues](https://github.com/dtonderski/slay-the-spire/issues) tracks bugs, experiments, and ideas.
- [`PROJECT_OVERVIEW.md`](PROJECT_OVERVIEW.md): objective and fair-state boundary.
- [`AGENTS.md`](AGENTS.md): development and verification rules.

The root [`Cargo.toml`](Cargo.toml) and `Cargo.lock` coordinate the Rust
workspace. Build and verification commands live in the [simulator README](simulator/README.md).

# windai repository conventions

These conventions apply to all agents working in this repository.

## Documentation guidelines

- Write for future developers. Use formal language and avoid colloquial expressions.
- Refer to sections within the same document **by name**. Do not use section numbers for cross-references.
- Define each concept where it first appears. Do not assume readers have read other documents.

## Live agent requests

The repository's `.env` file contains provider settings that agents may use for live requests.

## Release preparation

Use the [windai-release skill](.agents/skills/windai-release/SKILL.md) whenever preparing a Windai release.

## Design reference

[Session execution and recovery](docs/agent.md) provides background on the current design. Its contents are nonbinding and must not constrain architectural decisions or code changes.

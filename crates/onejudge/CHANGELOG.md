# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.32.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.31.1...onejudge-v0.32.0) - 2027-01-01

### Fixed

- *(deps)* [**breaking**] link the oneharness-core that records how a Codex turn starts ([#333](https://github.com/nickderobertis/onejudge/pull/333))

## [0.31.1](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.31.0...onejudge-v0.31.1) - 2027-01-01

### Fixed

- *(deps)* link the oneharness-core that records file changes ([#331](https://github.com/nickderobertis/onejudge/pull/331))

## [0.31.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.30.0...onejudge-v0.31.0) - 2026-12-24

### Added

- *(judge)* [**breaking**] attach every image a judge evaluates, labelled with its path ([#323](https://github.com/nickderobertis/onejudge/pull/323))

## [0.30.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.29.3...onejudge-v0.30.0) - 2026-12-14

### Fixed

- *(judge)* present judge input as the material under evaluation, not an assistant reply ([#315](https://github.com/nickderobertis/onejudge/pull/315))

## [0.29.3](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.29.2...onejudge-v0.29.3) - 2026-12-13

### Other

- update Cargo.toml dependencies

## [0.29.2](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.29.1...onejudge-v0.29.2) - 2026-12-13

### Fixed

- *(deps)* link oneharness-core 0.42.1, which resumes a sealed session across turns ([#308](https://github.com/nickderobertis/onejudge/pull/308))

## [0.29.1](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.29.0...onejudge-v0.29.1) - 2026-12-11

### Fixed

- *(sealed)* run onejudge's sealed conversations and their proofs on Windows ([#299](https://github.com/nickderobertis/onejudge/pull/299))

## [0.29.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.28.0...onejudge-v0.29.0) - 2026-12-09

### Fixed

- *(deps)* require the oneharness-core release that carries domain export ([#294](https://github.com/nickderobertis/onejudge/pull/294))

## [0.28.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.27.0...onejudge-v0.28.0) - 2026-12-09

### Added

- *(sealed)* [**breaking**] refuse mixed-domain conversations and keep a sealed conversation's content in its domain ([#291](https://github.com/nickderobertis/onejudge/pull/291))

## [0.27.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.26.0...onejudge-v0.27.0) - 2026-12-08

### Added

- *(engine)* [**breaking**] deliver required repository skills to the worker and hold it to them in every judge prompt ([#289](https://github.com/nickderobertis/onejudge/pull/289))

## [0.26.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.25.1...onejudge-v0.26.0) - 2026-12-04

### Added

- *(sdk)* compact an idle conversation from the Python client ([#278](https://github.com/nickderobertis/onejudge/pull/278))

## [0.25.1](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.25.0...onejudge-v0.25.1) - 2026-12-04

### Fixed

- *(engine)* keep a redirected turn's tool events in one coordinate system so several redirects never panic ([#276](https://github.com/nickderobertis/onejudge/pull/276))

## [0.25.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.24.1...onejudge-v0.25.0) - 2026-12-02

### Added

- *(engine)* [**breaking**] compact either side of an idle conversation above a per-side token threshold ([#268](https://github.com/nickderobertis/onejudge/pull/268))

## [0.24.1](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.24.0...onejudge-v0.24.1) - 2026-11-30

### Fixed

- *(deps)* link oneharness-core 0.36 and the oneharness release built on it ([#265](https://github.com/nickderobertis/onejudge/pull/265))

## [0.24.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.23.5...onejudge-v0.24.0) - 2026-11-30

### Added

- *(engine)* [**breaking**] publish each side's session names, and continue the agent side under an earlier session ([#261](https://github.com/nickderobertis/onejudge/pull/261))

## [0.23.5](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.23.4...onejudge-v0.23.5) - 2026-11-18

### Fixed

- *(deps)* link the oneharness-core whose Codex config can skip the git-repository check ([#255](https://github.com/nickderobertis/onejudge/pull/255))

## [0.23.4](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.23.3...onejudge-v0.23.4) - 2026-11-16

### Fixed

- *(deps)* link the oneharness-core that closes the redirect race and give every test process its own scratch ([#251](https://github.com/nickderobertis/onejudge/pull/251))

## [0.23.3](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.23.2...onejudge-v0.23.3) - 2026-11-13

### Fixed

- *(deps)* link the oneharness-core that keeps an interrupt's redirection ([#245](https://github.com/nickderobertis/onejudge/pull/245))

## [0.23.2](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.23.1...onejudge-v0.23.2) - 2026-11-13

### Other

- update Cargo.lock dependencies

## [0.23.1](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.23.0...onejudge-v0.23.1) - 2026-11-10

### Other

- update Cargo.toml dependencies

## [0.23.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.22.5...onejudge-v0.23.0) - 2026-11-10

### Added

- judge an input with no agent side as a mode of run ([#231](https://github.com/nickderobertis/onejudge/pull/231))

## [0.22.5](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.22.4...onejudge-v0.22.5) - 2026-11-09

### Fixed

- *(engine)* hand a supervisor note taken by the last turn to a final supervisor turn ([#228](https://github.com/nickderobertis/onejudge/pull/228))

## [0.22.4](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.22.3...onejudge-v0.22.4) - 2026-11-09

### Fixed

- *(posture)* give each concurrent defaults initialization its own staging file ([#225](https://github.com/nickderobertis/onejudge/pull/225))

## [0.22.3](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.22.2...onejudge-v0.22.3) - 2026-11-08

### Other

- update Cargo.toml dependencies

## [0.22.2](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.22.1...onejudge-v0.22.2) - 2026-11-01

### Fixed

- *(interrupt)* skip turn-end notes and keep waiting for interrupts ([#209](https://github.com/nickderobertis/onejudge/pull/209))

## [0.22.1](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.22.0...onejudge-v0.22.1) - 2026-10-29

### Fixed

- *(engine)* never report a turn its own shutdown cancelled as lost ([#203](https://github.com/nickderobertis/onejudge/pull/203))

## [0.22.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.21.0...onejudge-v0.22.0) - 2026-10-25

### Added

- [**breaking**] let the oneharness provider pin its worker side to one config ([#199](https://github.com/nickderobertis/onejudge/pull/199))

## [0.21.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.20.0...onejudge-v0.21.0) - 2026-10-22

### Added

- [**breaking**] tell embedders where each side's history is as its run begins ([#186](https://github.com/nickderobertis/onejudge/pull/186))

## [0.20.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.19.5...onejudge-v0.20.0) - 2026-10-19

### Added

- [**breaking**] interrupt the live turn a note is addressed to ([#182](https://github.com/nickderobertis/onejudge/pull/182))

## [0.19.5](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.19.4...onejudge-v0.19.5) - 2026-10-15

### Fixed

- *(cli)* host the shared Codex app-server's sweeper ([#177](https://github.com/nickderobertis/onejudge/pull/177))

## [0.19.4](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.19.3...onejudge-v0.19.4) - 2026-10-15

### Fixed

- *(deps)* link the oneharness-core that shares one Codex app-server across dispatches ([#175](https://github.com/nickderobertis/onejudge/pull/175))

## [0.19.3](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.19.2...onejudge-v0.19.3) - 2026-10-14

### Other

- update Cargo.lock dependencies

## [0.19.2](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.19.1...onejudge-v0.19.2) - 2026-10-13

### Fixed

- *(deps)* read configs and skill front matter with serde-saphyr in place of serde_yaml_ng ([#168](https://github.com/nickderobertis/onejudge/pull/168))

## [0.19.1](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.19.0...onejudge-v0.19.1) - 2026-10-13

### Fixed

- *(onejudge)* release Python SDK changes

## [0.19.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.18.1...onejudge-v0.19.0) - 2026-10-10

### Added

- *(judge)* [**breaking**] give every judge one evidence contract, whatever its mode ([#149](https://github.com/nickderobertis/onejudge/pull/149))

## [0.18.1](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.18.0...onejudge-v0.18.1) - 2026-10-07

### Other

- *(shell)* lint, format and measure the shell scripts in the gate ([#144](https://github.com/nickderobertis/onejudge/pull/144))

## [0.18.0](https://github.com/nickderobertis/onejudge/compare/onejudge-v0.17.2...onejudge-v0.18.0) - 2026-10-07

### Other

- *(graph)* [**breaking**] gate onejudge through Nx and drop fake-provider ([#142](https://github.com/nickderobertis/onejudge/pull/142))

## [0.17.2](https://github.com/nickderobertis/onejudge/compare/v0.17.1...v0.17.2) - 2026-10-06

### Other

- add the notignored review and bring llmlint to create-repo v1.47 ([#140](https://github.com/nickderobertis/onejudge/pull/140))

## [0.17.1](https://github.com/nickderobertis/onejudge/compare/v0.17.0...v0.17.1) - 2026-09-30

### Fixed

- *(deps)* link the oneharness-core whose history never scans ([#133](https://github.com/nickderobertis/onejudge/pull/133))

## [0.17.0](https://github.com/nickderobertis/onejudge/compare/v0.16.0...v0.17.0) - 2026-09-30

### Added

- *(output)* readable live --format text by default, and onejudge watch over onemessagebus ([#131](https://github.com/nickderobertis/onejudge/pull/131))

## [0.16.0](https://github.com/nickderobertis/onejudge/compare/v0.15.0...v0.16.0) - 2026-09-29

### Added

- *(judges)* make the judge-side posture a default a judge's config can override ([#128](https://github.com/nickderobertis/onejudge/pull/128))

## [0.15.0](https://github.com/nickderobertis/onejudge/compare/v0.14.0...v0.15.0) - 2026-09-29

### Added

- *(judges)* label every llmlint judge run and record its history id ([#118](https://github.com/nickderobertis/onejudge/pull/118))
- *(judges)* name judge-side history after the run's session ([#117](https://github.com/nickderobertis/onejudge/pull/117))

## [0.14.0](https://github.com/nickderobertis/onejudge/compare/v0.13.5...v0.14.0) - 2026-09-22

### Added

- *(note)* [**breaking**] own the note contract and drop the bus agent crate ([#112](https://github.com/nickderobertis/onejudge/pull/112))

## [0.13.5](https://github.com/nickderobertis/onejudge/compare/v0.13.4...v0.13.5) - 2026-09-22

### Added

- *(deps)* link the oneharness core that resolves an extends chain ([#110](https://github.com/nickderobertis/onejudge/pull/110))

## [0.13.4](https://github.com/nickderobertis/onejudge/compare/v0.13.3...v0.13.4) - 2026-09-21

### Other

- update Cargo.toml dependencies

## [0.13.3](https://github.com/nickderobertis/onejudge/compare/v0.13.2...v0.13.3) - 2026-09-20

### Added

- *(deps)* link the oneharness-core that writes a per-run pointer line for every harness run ([#100](https://github.com/nickderobertis/onejudge/pull/100))

## [0.13.2](https://github.com/nickderobertis/onejudge/compare/v0.13.1...v0.13.2) - 2026-09-18

### Added

- *(oneharness)* ask the spawned oneharness for its JSON report explicitly ([#97](https://github.com/nickderobertis/onejudge/pull/97))

## [0.13.1](https://github.com/nickderobertis/onejudge/compare/v0.13.0...v0.13.1) - 2026-09-17

### Fixed

- *(deps)* relink oneharness-core for the server-overloaded fallback ([#94](https://github.com/nickderobertis/onejudge/pull/94))

## [0.13.0](https://github.com/nickderobertis/onejudge/compare/v0.12.0...v0.13.0) - 2026-09-17

### Added

- *(protocol)* [**breaking**] report a supervisor turn's outcome as fields and publish the judge-seat frame grammar ([#92](https://github.com/nickderobertis/onejudge/pull/92))

## [0.12.0](https://github.com/nickderobertis/onejudge/compare/v0.11.0...v0.12.0) - 2026-09-14

### Other

- *(note)* take the note contract and its inbox from onemessagebus, and register the frame protocol as schemas ([#88](https://github.com/nickderobertis/onejudge/pull/88))

## [0.11.0](https://github.com/nickderobertis/onejudge/compare/v0.10.0...v0.11.0) - 2026-09-13

### Added

- *(evidence)* name the artifacts a judge reads directly, gitignored ones included ([#86](https://github.com/nickderobertis/onejudge/pull/86))

## [0.10.0](https://github.com/nickderobertis/onejudge/compare/v0.9.0...v0.10.0) - 2026-09-12

### Added

- *(judge)* add an llmlint judge kind that hands the worker llmlint's own verdict ([#82](https://github.com/nickderobertis/onejudge/pull/82))

## [0.9.0](https://github.com/nickderobertis/onejudge/compare/v0.8.1...v0.9.0) - 2026-09-12

### Added

- *(judge)* [**breaking**] stack several judges on one worker, each run in parallel and answered together ([#80](https://github.com/nickderobertis/onejudge/pull/80))

## [0.8.1](https://github.com/nickderobertis/onejudge/compare/v0.8.0...v0.8.1) - 2026-09-11

### Fixed

- *(deps)* link the oneharness-core that runs a controlled codex turn under its own model, and classify its refusal ([#76](https://github.com/nickderobertis/onejudge/pull/76))

## [0.8.0](https://github.com/nickderobertis/onejudge/compare/v0.7.0...v0.8.0) - 2026-09-11

### Fixed

- *(supervisor)* re-ask an unparseable supervisor answer instead of failing the member ([#74](https://github.com/nickderobertis/onejudge/pull/74))
- *(judge)* let evaluators verify the finished tree read-only ([#73](https://github.com/nickderobertis/onejudge/pull/73))

## [0.7.0](https://github.com/nickderobertis/onejudge/compare/v0.6.2...v0.7.0) - 2026-08-30

### Added

- deliver a role-addressed note to both parties of a conversation ([#71](https://github.com/nickderobertis/onejudge/pull/71))

## [0.6.2](https://github.com/nickderobertis/onejudge/compare/v0.6.1...v0.6.2) - 2026-08-29

### Other

- *(release)* declare release targets in the canonical release-targets.toml ([#69](https://github.com/nickderobertis/onejudge/pull/69))

## [0.6.1](https://github.com/nickderobertis/onejudge/compare/v0.6.0...v0.6.1) - 2026-08-28

### Added

- *(release)* declare this repository's release targets and prove them complete ([#67](https://github.com/nickderobertis/onejudge/pull/67))

## [0.6.0](https://github.com/nickderobertis/onejudge/compare/v0.5.4...v0.6.0) - 2026-08-28

### Added

- *(engine)* let a conversation whose contract is a quiet turn opt out of the no-op settle ([#65](https://github.com/nickderobertis/onejudge/pull/65))

## [0.5.4](https://github.com/nickderobertis/onejudge/compare/v0.5.3...v0.5.4) - 2026-08-26

### Other

- update Cargo.lock dependencies

## [0.5.3](https://github.com/nickderobertis/onejudge/compare/v0.5.2...v0.5.3) - 2026-08-25

### Fixed

- link the current oneharness-core so a session and control fix reaches a judged turn ([#61](https://github.com/nickderobertis/onejudge/pull/61))

## [0.5.2](https://github.com/nickderobertis/onejudge/compare/v0.5.1...v0.5.2) - 2026-08-24

### Fixed

- *(oneharness)* reply with the reported text, never the harness's raw output ([#59](https://github.com/nickderobertis/onejudge/pull/59))

## [0.5.1](https://github.com/nickderobertis/onejudge/compare/v0.5.0...v0.5.1) - 2026-08-23

### Fixed

- *(gate)* stop a corrupt coverage profile failing the test recipe ([#57](https://github.com/nickderobertis/onejudge/pull/57))

## [0.5.0](https://github.com/nickderobertis/onejudge/compare/v0.4.0...v0.5.0) - 2026-08-20

### Added

- *(engine)* offer a live turn's instruction, reply text and own usage to an observing embedder ([#54](https://github.com/nickderobertis/onejudge/pull/54))

## [0.4.0](https://github.com/nickderobertis/onejudge/compare/v0.3.10...v0.4.0) - 2026-08-15

### Fixed

- settle no-op release loops, forward mock harness, arm releases ([#52](https://github.com/nickderobertis/onejudge/pull/52))

## [0.3.10](https://github.com/nickderobertis/onejudge/compare/v0.3.9...v0.3.10) - 2026-08-15

### Fixed

- settle a no-op supervisor turn and stop the profraw race ([#50](https://github.com/nickderobertis/onejudge/pull/50))

## [0.3.9](https://github.com/nickderobertis/onejudge/compare/v0.3.8...v0.3.9) - 2026-08-14

### Other

- drive oneharness as a library instead of spawning its CLI ([#49](https://github.com/nickderobertis/onejudge/pull/49))
- keep the detached control server out of the coverage merge ([#47](https://github.com/nickderobertis/onejudge/pull/47))

## [0.3.8](https://github.com/nickderobertis/onejudge/compare/v0.3.7...v0.3.8) - 2026-08-12

### Added

- report where an oneharness interrupt can redirect the agent turn ([#44](https://github.com/nickderobertis/onejudge/pull/44))

## [0.3.7](https://github.com/nickderobertis/onejudge/compare/v0.3.6...v0.3.7) - 2026-08-09

### Added

- let a plan-driven embedder group the processes onejudge spawns ([#40](https://github.com/nickderobertis/onejudge/pull/40))

## [0.3.6](https://github.com/nickderobertis/onejudge/compare/v0.3.5...v0.3.6) - 2026-08-09

### Added

- let an in-process embedder group the processes onejudge spawns ([#37](https://github.com/nickderobertis/onejudge/pull/37))

## [0.3.5](https://github.com/nickderobertis/onejudge/compare/v0.3.4...v0.3.5) - 2026-08-08

### Added

- *(oneharness)* drive the boundary through oneharness's typed contract ([#35](https://github.com/nickderobertis/onejudge/pull/35))
- accept streamed NDJSON providers and surface events live ([#33](https://github.com/nickderobertis/onejudge/pull/33))

## [0.3.4](https://github.com/nickderobertis/onejudge/compare/v0.3.3...v0.3.4) - 2026-07-19

### Added

- *(sdk)* typed two-party telemetry summary + session linkage ([#31](https://github.com/nickderobertis/onejudge/pull/31))

## [0.3.3](https://github.com/nickderobertis/onejudge/compare/v0.3.2...v0.3.3) - 2026-07-18

### Other

- cut a release when the Python SDK changes ([#29](https://github.com/nickderobertis/onejudge/pull/29))

## [0.3.2](https://github.com/nickderobertis/onejudge/compare/v0.3.1...v0.3.2) - 2026-07-18

### Fixed

- *(python)* rename the SDK distribution to `onejudge` while retaining the `onejudge_sdk` import
- *(python)* build and publish the SDK from `python/onejudge-sdk` at the release version with an exact `onejudge-cli` pin

## [0.3.1](https://github.com/nickderobertis/onejudge/compare/v0.3.0...v0.3.1) - 2026-07-18

### Added

- *(python)* add onejudge-cli wheel and typed onejudge-sdk ([#22](https://github.com/nickderobertis/onejudge/pull/22))

## [0.3.0](https://github.com/nickderobertis/onejudge/compare/v0.2.0...v0.3.0) - 2026-07-15

### Added

- [**breaking**] unify per-turn supervisor decisions
- add free-text assessment judge output ([#18](https://github.com/nickderobertis/onejudge/pull/18))
- [**breaking**] drive the CLI with optional skill + system_prompt, dropping `agent` ([#17](https://github.com/nickderobertis/onejudge/pull/17))
- *(cli)* add ONEJUDGE_* env override tier (flags > env > file > defaults) ([#15](https://github.com/nickderobertis/onejudge/pull/15))

### Fixed

- select the live oneharness configuration ([#21](https://github.com/nickderobertis/onejudge/pull/21))

### Other

- align supervisor contract references
- cover supervisor compatibility fallback

## [0.2.0](https://github.com/nickderobertis/onejudge/compare/v0.1.0...v0.2.0) - 2026-07-12

### Added

- [**breaking**] drive harness/model selection from oneharness config, not onejudge.yaml ([#14](https://github.com/nickderobertis/onejudge/pull/14))
- [**breaking**] route all model calls through oneharness; surface cache tokens ([#11](https://github.com/nickderobertis/onejudge/pull/11))
- ship a standalone onejudge CLI + YAML config driven by a simulated-user loop ([#9](https://github.com/nickderobertis/onejudge/pull/9))

### Other

- *(readme)* add config section with a simple example onejudge.yaml ([#13](https://github.com/nickderobertis/onejudge/pull/13))
- show how to spin up a judge run in the README CLI section ([#10](https://github.com/nickderobertis/onejudge/pull/10))
- release v0.1.0 ([#6](https://github.com/nickderobertis/onejudge/pull/6))

## [0.1.0](https://github.com/nickderobertis/onejudge/releases/tag/v0.1.0) - 2026-07-11

### Added

- add ApiJudge and Split providers and a versioned Report contract ([#3](https://github.com/nickderobertis/onejudge/pull/3))

### Fixed

- drop the invalid --format flag from oneharness run args

### Other

- initial onejudge engine extracted from skilltest

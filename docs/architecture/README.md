# localbyte architecture

**Date:** 2026-12-02  
**Status:** Deferred, unapproved recommendations. Revisit after implementing more vertical slices; do not treat these documents as implementation requirements.

The approved architecture remains one Rust daemon per workstation, local TOML configuration, no database or central server, a Rust in-container runner, and an embedded TypeScript/Preact UI. Continue the roadmap using confirmed requirements and only the refinements needed for each slice. Broader recommendations below require a later review before adoption.

## Overview

Keep the approved topology: **one installed Rust daemon per workstation, local TOML, no database, no central server, one Rust runner per managed container, and an embedded TypeScript/Preact UI**. Evolve the existing three-crate workspace rather than replacing it with an orchestration framework. The daemon owns local intent validation and operations; the runner alone owns its child process group; remote state is a timestamped cache.

Preserve Slice 1/2's fixed runner singleton, uncertainty marker, nonce-attributed launches, generation/liveness/health checks, literal argv, and browser guards. Extract boundaries incrementally as switching, Compose controls and networking need them. Keep the bounded Docker CLI adapter for v1; moving to Bollard is optional, not an architectural prerequisite.

## Reading order

| Document | Covers |
|---|---|
| [01. Structure](01.structure.md) | Current implementation and evidence, topology diagram, crates, modules and dependency direction |
| [02. Workloads](02.workloads.md) | Configuration, versions/models, runner identity, Compose semantics, GPU policy and locking |
| [03. State and operations](03.state-and-operations.md) | Published state, durable acceptance, deduplication, execution and reconciliation |
| [04. API and networking](04.api-and-networking.md) | Owner/routed APIs, browser updates, discovery, peer availability and LAN safety |
| [05. Delivery](05.delivery.md) | Metrics, packaging, vertical-slice migration, testing and acceptance gates |
| [06. Decisions](06.decisions.md) | Prioritized decisions, alternatives, risks and proposed next steps |

Start with structure for the overall design, or decisions for the unresolved choices. Each topic links to related contracts rather than maintaining a second copy.

## Sources and status

- [Requirements](../01.specs.md): approved scope and deployment choices.
- [Technical design](../02.technical-design.md): original design proposal and Slice 2 implementation note.
- [Roadmap](../03.roadmap.md): delivery slices and implementation status.
- [Runner validation](../04.runner-prototype.md): supervisor mechanics and compatibility evidence.
- [Slice 2 validation](../05.slice2-validation.md): local-model acceptance and known limitations.
- [Discovery spike](../06.discovery-spike.md): same-host findings and pending two-machine acceptance.

The proposal was grounded in those documents and the Slice 1/2 working tree. Code paths are repository-relative; line ranges are review-time references and may move. Current implementation, target recommendations and alternatives are distinguished throughout. This documentation does not authorize workload launches, Docker/network changes, or discovery-transfer work.

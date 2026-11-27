# Story D10-1: Multi-Tenant Reading Room Isolation and Storage

Status: drafted

## User Story

As a **workspace administrator**,  
I want to provision personal and team workspaces with isolated data and access,  
So that people can switch workspaces safely on a shared service.

## Priority

P0

## Scope

Workspace identity, Tenant-local data, Blob and key isolation, Atomic publish and recovery.

## Architectural Context

D10-1 establishes the hosted tenancy, storage and authorization contracts for every downstream story. [Reading Room architecture](../../../architecture/READING-ROOM-AND-DECISION-SERVER.md)

## Acceptance Criteria

1. **Workspace identity.** Passkey and OIDC sign-in resolves a Tamma account with one personal workspace and separate team memberships. Administrative authority stops at the selected workspace.

2. **Tenant-local data.** Colliding slugs and resource IDs resolve only in the selected workspace. Lists, FTS and counts omit unauthorized projects and tenants.

3. **Blob and key isolation.** Identical uploads in separate tenants yield independent encrypted objects. A hash alone grants no read or reuse.

4. **Atomic publish and recovery.** Concurrent commits against one base yield one version and a 409. Failed upload, GC or restore preserves referenced files and tenant fences.

## Technical Notes

Cross-tenant storage credentials are broad at the infrastructure level. Centralize prefix construction and test the storage gateway independently of route checks. [Implementation plan](./implementation-plan.md)

## Dependencies

- [Epic D2](../../epic-D2/README.md)

## Estimated Effort

10–14 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-27 | 1.0.0 | Initial story draft | Codex |

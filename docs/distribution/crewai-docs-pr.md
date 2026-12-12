# Draft: docs PR to crewAIInc/crewAI listing the FluctlightDB memory backend

Status: **draft only, not opened.** Nothing here has been sent to crewAIInc.

Target: `crewAIInc/crewAI`, branch off `main`. CrewAI's CONTRIBUTING asks for a
`docs/...` branch name, e.g. `docs/fluctlightdb-memory-backend`.

Update 2026-12-12: the patch still applies cleanly to crewAI main (`a3bed5ba`), and the contract tests
pass on crewai 1.15.52 and 1.15.51 with fluctlightdb 0.5.24 (see `results/m5-2026-12-12.json`).
Still not opened. Blockers 1 and 2 below are open. Also note: earlier PRs adding a third-party
backend to this page (#6277, #6410, #4853, #9370) were all closed unmerged. Two were closed
for lacking a linked open issue, one was withdrawn by its author, and on #4853 a maintainer said
external tool additions weren't being accepted. Expect this one may be declined too.

Pages: `docs/edge/{en,pt-BR,ko,ar}/concepts/memory.mdx`, section "Storage Backend". That
section's "Custom backend" bullet already points to the third-party `crewai-mongodb-memory`
package. The diff below was made against crewAI commit `ee707938a46f59736d7bf27ed200ee46de884278`
(2026-11-08), the latest commit touching the English page on 2026-12-11. `git apply --check`
passes for all four files at that commit. The versioned snapshots (`docs/v1.x/...`) are left alone.

## Before opening (blockers)

1. **Publish `crewai-fluctlightdb` to PyPI first.** Otherwise the docs would name a package
   nobody can `pip install`. Today it exists only in this repo (`integrations/crewai-fluctlightdb`).
2. **Open an issue first.**
   - CrewAI's `.github/CONTRIBUTING.md`: first-time contributors must link an existing
     **open** issue in the PR title or body.
   - PRs without one are closed automatically and labelled `needs-issue`.
   - Suggested issue title: `docs: list community memory StorageBackend packages (FluctlightDB)`.
3. **`llm-generated` label.** CrewAI's CONTRIBUTING requires this label on any PR, issue, or doc
   change whose content was authored by an AI agent or coding assistant. Unlabelled ones
   "may be closed without review". Apply it if that applies to this PR.
4. **Translations.** CONTRIBUTING asks for parity across `en`, `ar`, `ko`, `pt-BR`.
   The pt-BR, ko and ar sentences below are proposed wording and need a native-speaker check.
5. **Re-run the contract tests against the CrewAI version current when opening:**
   `integrations/crewai-fluctlightdb/scripts/run_crewai_contract_tests.sh <tag>`. Results for 1.15.51 are below.

## PR title

```
docs: list crewai-fluctlightdb as a memory storage backend
```

## PR body

```markdown
## Related issue

Fixes #<issue number>

## Summary

The memory page's "Storage Backend" section points readers to one third-party
`StorageBackend` implementation (`crewai-mongodb-memory`). This adds one sentence
for `crewai-fluctlightdb`, a local, embedded backend that stores memories in
FluctlightDB (MIT OR Apache-2.0). Docs-only change; no code in this repo changes.

The package implements `crewai.memory.storage.backend.StorageBackend`
(sync and async methods) and can be used as `Memory(storage=FluctlightDBStorage(path))`
or, after `register_storage_factory()`, as `Memory(storage="fluctlightdb:<path>")`.
Its README lists what it does not support, e.g. `search()` is a linear cosine scan
with no ANN index.

## Verification

- [ ] Tests added or updated for the changed behavior (docs-only; n/a)
- [x] Relevant tests and quality checks pass locally:
  - CrewAI's own `lib/crewai/tests/memory/test_storage_backend_contract.py` and
    `test_storage_backend_async_parity.py` at tag 1.15.51, unmodified, with the
    backend substituted for the `lancedb` fixture param: 41 passed, 0 failed
    (the 41 `qdrant_edge` param ids were skipped, qdrant-edge-py not installed).
  - English, Portuguese, Korean and Arabic pages updated in the same place.

## Additional context

Package: https://github.com/voxmastery/FluctlightDB/tree/main/integrations/crewai-fluctlightdb
(PyPI: https://pypi.org/project/crewai-fluctlightdb/ once published).
Happy to reword, move this to a separate "community backends" list, or drop it if
you'd rather not list third-party packages on this page.
```

## Proposed diff

```diff
--- a/docs/edge/en/concepts/memory.mdx
+++ b/docs/edge/en/concepts/memory.mdx
@@ -762,7 +762,7 @@
 ## Storage Backend
 
 - **Default**: LanceDB, stored under `./.crewai/memory` (or `$CREWAI_STORAGE_DIR/memory` if the env var is set, or the path you pass as `storage="path/to/dir"`).
-- **Custom backend**: Implement the `StorageBackend` protocol (see `crewai.memory.storage.backend`) and pass an instance to `Memory(storage=your_backend)`. For production deployments, you can use `MongoDBStorageBackend` from the `crewai-mongodb-memory` package. To learn more, see the [MongoDB implementation tutorial](https://www.mongodb.com/docs/atlas/ai-integrations/crewai/agent-memory/).
+- **Custom backend**: Implement the `StorageBackend` protocol (see `crewai.memory.storage.backend`) and pass an instance to `Memory(storage=your_backend)`. For production deployments, you can use `MongoDBStorageBackend` from the `crewai-mongodb-memory` package. To learn more, see the [MongoDB implementation tutorial](https://www.mongodb.com/docs/atlas/ai-integrations/crewai/agent-memory/). For a local, embedded store, you can use `FluctlightDBStorage` from the `crewai-fluctlightdb` package, which keeps memories in [FluctlightDB](https://github.com/voxmastery/FluctlightDB) (see the [package README](https://github.com/voxmastery/FluctlightDB/tree/main/integrations/crewai-fluctlightdb)).
 
 
 ## Discovery
--- a/docs/edge/pt-BR/concepts/memory.mdx
+++ b/docs/edge/pt-BR/concepts/memory.mdx
@@ -758,7 +758,7 @@
 ## Backend de Armazenamento
 
 - **Padrão**: LanceDB, armazenado em `./.crewai/memory` (ou `$CREWAI_STORAGE_DIR/memory` se a variável de ambiente estiver definida, ou o caminho que você passar como `storage="path/to/dir"`).
-- **Backend customizado**: Implemente o protocolo `StorageBackend` (veja `crewai.memory.storage.backend`) e passe uma instância para `Memory(storage=your_backend)`. Para implantações em produção, você pode usar o `MongoDBStorageBackend` do pacote `crewai-mongodb-memory`. Para saber mais, veja o [tutorial de implementação do MongoDB](https://www.mongodb.com/docs/atlas/ai-integrations/crewai/agent-memory/).
+- **Backend customizado**: Implemente o protocolo `StorageBackend` (veja `crewai.memory.storage.backend`) e passe uma instância para `Memory(storage=your_backend)`. Para implantações em produção, você pode usar o `MongoDBStorageBackend` do pacote `crewai-mongodb-memory`. Para saber mais, veja o [tutorial de implementação do MongoDB](https://www.mongodb.com/docs/atlas/ai-integrations/crewai/agent-memory/). Para um armazenamento local e embarcado, você pode usar o `FluctlightDBStorage` do pacote `crewai-fluctlightdb`, que guarda as memórias no [FluctlightDB](https://github.com/voxmastery/FluctlightDB) (veja o [README do pacote](https://github.com/voxmastery/FluctlightDB/tree/main/integrations/crewai-fluctlightdb)).
 
 
 ## Descoberta
--- a/docs/edge/ko/concepts/memory.mdx
+++ b/docs/edge/ko/concepts/memory.mdx
@@ -758,7 +758,7 @@
 ## 스토리지 백엔드
 
 - **기본값**: LanceDB, `./.crewai/memory` 아래에 저장 (또는 환경 변수가 설정된 경우 `$CREWAI_STORAGE_DIR/memory`, 또는 `storage="path/to/dir"`로 전달한 경로).
-- **사용자 정의 백엔드**: `StorageBackend` 프로토콜을 구현하고(`crewai.memory.storage.backend` 참조) `Memory(storage=your_backend)`에 인스턴스를 전달합니다. 프로덕션 배포의 경우 `crewai-mongodb-memory` 패키지의 `MongoDBStorageBackend`를 사용할 수 있습니다. 자세한 내용은 [MongoDB 구현 튜토리얼](https://www.mongodb.com/docs/atlas/ai-integrations/crewai/agent-memory/)을 참고하세요.
+- **사용자 정의 백엔드**: `StorageBackend` 프로토콜을 구현하고(`crewai.memory.storage.backend` 참조) `Memory(storage=your_backend)`에 인스턴스를 전달합니다. 프로덕션 배포의 경우 `crewai-mongodb-memory` 패키지의 `MongoDBStorageBackend`를 사용할 수 있습니다. 자세한 내용은 [MongoDB 구현 튜토리얼](https://www.mongodb.com/docs/atlas/ai-integrations/crewai/agent-memory/)을 참고하세요. 로컬 임베디드 저장소가 필요하면 `crewai-fluctlightdb` 패키지의 `FluctlightDBStorage`를 사용할 수 있으며, 메모리는 [FluctlightDB](https://github.com/voxmastery/FluctlightDB)에 저장됩니다([패키지 README](https://github.com/voxmastery/FluctlightDB/tree/main/integrations/crewai-fluctlightdb) 참고).
 
 
 ## 탐색(Discovery)
--- a/docs/edge/ar/concepts/memory.mdx
+++ b/docs/edge/ar/concepts/memory.mdx
@@ -758,7 +758,7 @@
 ## واجهة التخزين
 
 - **الافتراضي**: LanceDB، مخزّن تحت `./.crewai/memory` (أو `$CREWAI_STORAGE_DIR/memory` إذا تم تعيين متغير البيئة، أو المسار الذي تمرره كـ `storage="path/to/dir"`).
-- **واجهة مخصصة**: نفّذ بروتوكول `StorageBackend` (انظر `crewai.memory.storage.backend`) ومرّر مثيلًا إلى `Memory(storage=your_backend)`. لعمليات النشر الإنتاجية، يمكنك استخدام `MongoDBStorageBackend` من حزمة `crewai-mongodb-memory`. لمعرفة المزيد، راجع [دليل تطبيق MongoDB](https://www.mongodb.com/docs/atlas/ai-integrations/crewai/agent-memory/).
+- **واجهة مخصصة**: نفّذ بروتوكول `StorageBackend` (انظر `crewai.memory.storage.backend`) ومرّر مثيلًا إلى `Memory(storage=your_backend)`. لعمليات النشر الإنتاجية، يمكنك استخدام `MongoDBStorageBackend` من حزمة `crewai-mongodb-memory`. لمعرفة المزيد، راجع [دليل تطبيق MongoDB](https://www.mongodb.com/docs/atlas/ai-integrations/crewai/agent-memory/). للتخزين المحلي المضمّن، يمكنك استخدام `FluctlightDBStorage` من حزمة `crewai-fluctlightdb`، التي تحفظ الذكريات في [FluctlightDB](https://github.com/voxmastery/FluctlightDB) (راجع [ملف README للحزمة](https://github.com/voxmastery/FluctlightDB/tree/main/integrations/crewai-fluctlightdb)).
 
 
 ## الاستكشاف
```

## Evidence for the test claim

- Command: `PYTHON=.venv/bin/python integrations/crewai-fluctlightdb/scripts/run_crewai_contract_tests.sh 1.15.51`
- Run on 2026-12-11 with crewai 1.15.51, fluctlightdb 0.5.22, fluctlightdb-native 0.5.22, Python 3.13.
- Counts are recorded in [`results/m5-2026-12-11.json`](results/m5-2026-12-11.json), together with
  the sha256 of the two upstream test files.

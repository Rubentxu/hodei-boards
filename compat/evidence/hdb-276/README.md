# HDB-276 [KUBE-02] — Evidencia de la puerta de licencia Fabric

Mecanismo entregado (sin decidir ninguna licencia): el lote base excluye
el proto vendorizado y el código generado desde él, y publicar un build
`fabric-wire` queda bloqueado mientras no exista una decisión del titular
registrada en `legal/fabric-concession.md`.

## Dónde vive cada pieza

| Pieza | Ruta / origen |
|---|---|
| Proto vendorizado | `crates/hodei-boards/proto/fabric_control.proto` (versionado; clones locales lo reciben) |
| Código generado | Solo bajo `OUT_DIR` de Cargo cuando se activa `fabric-wire` (`crates/hodei-boards/build.rs` → `tonic::include_proto!` en `src/fabric_wire.rs`); nunca versionado |
| Inventario Fabric | `pipelinek-fabric@7f9da6bf505add115a3eb386b913135f66fbea59:tools/license-spdx.tsv`, fila `adapters/control-api/proto` = `AGPL-3.0-or-later` |
| Registro de concesión | `legal/fabric-concession.md` en Boards: `decision: pending` (no hay concesión aplicable registrada) |

## Comandos reproducibles (desde la raíz del repo)

```
python3 scripts/fabric_gate.py verify-proto --fabric-repo <checkout pipelinek-fabric>
python3 scripts/fabric_gate.py check-base
python3 scripts/fabric_gate.py check-connector
python3 scripts/test_fabric_gate.py
python3 scripts/fabric_gate.py evidence --fabric-repo <checkout> --out compat/evidence/hdb-276/receipt.json
```

Versiones de la corrida registrada: ver `versions` en `receipt.json`
(Python, cargo, rustc, git). Sin secretos: ningún comando lee credenciales.

## Resultados ejecutados

- **AC1 — lote base sin proto ni stubs: PASS.**
  `cargo package --list -p hodei-boards --offline --allow-dirty`: 410
  entradas (411 antes del cambio), sin `proto/fabric_control.proto`.
  `git archive HEAD` (el mecanismo de los tarballs automáticos): sin el
  proto. Sin `*.pb.rs` versionados. Contexto OCI: `proto/` añadido a
  `.dockerignore` (el Dockerfile multi-stage solo copia el binario a la
  imagen final).
- **AC2 — conector bloqueado sin decisión: PASS (bloqueo correcto).**
  `check-connector` con el registro actual (`pending`) sale con código 1:
  decisión no concedida, titular vacío, `recorded_in_fabric: false`, ruta
  `none-approved`. La puerta exige además la revisión Fabric exactamente
  pineada (`7f9da6b…`), `fabric_repo`, rutas del proto en ambos árboles,
  `fabric_spdx` e inventario contrastados, y rechaza claves duplicadas.
  Control positivo sintético (registro temporal fuera del repo, completo):
  permitido. Controles negativos sintéticos (SHA inventado,
  `recorded_in_fabric: false` con todo lo demás correcto, revisión
  distinta de la pineada): bloqueados. Todo ello en
  `scripts/test_fabric_gate.py` (21 tests OK, corregido en `3d92577`).
- **Bytes proto vs inventario Fabric: PASS.**
  SHA-256 vendorizado = SHA-256 en Fabric@7f9da6b =
  `812949e01e66c2c3b444bc386b926eb74a8bd3aa5e41eda7d531055c6f587b56`;
  fila del inventario: `adapters/control-api/proto AGPL-3.0-or-later LICENSE`.

## Bloqueado / omitido (honesto)

- **Decisión legal: PENDIENTE (humana).** No existe concesión registrada
  aplicable en Boards ni permiso visible en el árbol de Fabric más allá
  de la oferta comercial de `NOTICE`/`LICENSING.md` (acuerdo escrito
  separado). Hasta que el titular la registre en ambos árboles, la
  publicación del conector sigue cerrada por diseño; esto es el
  resultado válido esperado, no un fallo del mecanismo.
- **Omitido:** publicación real (ninguna autorizada), PipelineK no
  ejecutado (sin cambios en `pipeline.kts`), suite Rust completa no
  repetida (`cargo check -p hodei-boards --offline` sí pasó; el cambio
  es de empaquetado/comentarios, sin lógica nueva en Rust).

## Reversión

Retirar `exclude`/`export-ignore`/la entrada de `.dockerignore` (tres
líneas) restaura el lote anterior. La puerta `fabric_gate.py` es aditiva.

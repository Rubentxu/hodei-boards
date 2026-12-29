# Registro de concesión del contrato Fabric (conector)

Este fichero es el registro trazable que exige la puerta de publicación
del conector Fabric (`fabric-wire`). Lo lee `scripts/fabric_gate.py
check-connector`. Sin una decisión registrada y completa en este fichero,
publicar cualquier artefacto construido con `fabric-wire` queda bloqueado.

## Estado registrado

```
decision: pending
holder:
fabric_repo: https://github.com/Rubentxu/pipelinek-fabric
fabric_revision: 7f9da6bf505add115a3eb386b913135f66fbea59
proto_path_in_fabric: adapters/control-api/proto/src/main/proto/fabric_control.proto
proto_path_in_boards: crates/hodei-boards/proto/fabric_control.proto
proto_sha256: 812949e01e66c2c3b444bc386b926eb74a8bd3aa5e41eda7d531055c6f587b56
fabric_spdx: AGPL-3.0-or-later
fabric_inventory: tools/license-spdx.tsv (fila adapters/control-api/proto)
route: none-approved
notices:
recorded_in_fabric: false
```

## Qué significa este estado

- **No hay concesión adicional registrada.** El proto vendorizado en
  Boards es byte-idéntico al de Fabric en la revisión fijada (SHA-256
  `812949e0…c6f587b56`, verificado por `scripts/fabric_gate.py
  verify-proto`). El inventario de Fabric (`tools/license-spdx.tsv` en
  esa revisión) marca el módulo `adapters/control-api/proto` como
  `AGPL-3.0-or-later`, y su `NOTICE`/`LICENSING.md` ofrecen una licencia
  comercial alternativa mediante acuerdo escrito separado con el titular.
- **La decisión legal está pendiente y es humana.** Este registro no
  concede ningún permiso y no lo afirma: declara que, a fecha de este
  fichero, ni una licencia permisiva adicional limitada al contrato y al
  cliente generado, ni una ruta AGPL aprobada con sus avisos, constan
  registradas en este repo. Nadie decide licencias desde el código.
- **Mientras tanto, el lote base excluye el contrato y sus stubs**
  (HDB-276 AC1): Cargo (`exclude = ["proto/**"]` en
  `crates/hodei-boards/Cargo.toml`), tarballs automáticos de fuente
  (`export-ignore` en `.gitattributes`) y contexto OCI (`.dockerignore`).
  El código generado por tonic/prost solo existe bajo `OUT_DIR` durante
  builds locales con `fabric-wire`; nunca se_versiona_ y no entra en el
  lote base.
- **Publicar el conector exige registrar antes** (HDB-276 AC2):
  1. la decisión del titular en este fichero (`decision: granted`,
     `holder` con nombre, `route: permissive-additional` o
     `route: agpl-approved`, y `notices:` con los avisos aplicables si
     la ruta es AGPL), conservando el destino exacto del proto y su
     SHA-256; y
  2. el registro equivalente en el árbol de Fabric
     (`recorded_in_fabric: true` solo cuando exista allí), porque la
     concesión nace en el repo que otorga el contrato.

## Comprobación

```
python3 scripts/fabric_gate.py check-connector   # hoy: bloqueado (pending)
python3 scripts/fabric_gate.py verify-proto --fabric-repo <checkout>
python3 scripts/fabric_gate.py check-base        # lote sin proto ni stubs
```

Evidencia ejecutada de estos comandos: `compat/evidence/hdb-276/`.

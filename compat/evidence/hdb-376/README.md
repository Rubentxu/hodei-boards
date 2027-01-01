# Evidencia HDB-376: compatibilidad verificada con Backlog.md 2.x y espacio multiproyecto

Reproducir:

```sh
python3 compat/runner/hdb376_provenance.py --verify
python3 compat/runner/hdb376_receipt.py \
  --candidate-bin target/debug/hodei-boards \
  --oracle-bin /ruta/al/backlog-oracle-236629be \
  --oracle-2x-bin /ruta/al/backlog-2.0.0
```

El recibo `compat/evidence/hdb-376/receipt.json` lo escribe
`compat/runner/hdb376_receipt.py`. Ejecuta suites selectas del workspace
(`hodei-boards-backlog --lib`, `decisions_journey`, `documents_journey`,
`config_journey`, `milestones_journey`, `import_preview`,
`managed_local_project` (solo export Markdown),
`hodei-boards-store --test local_project` (importacion y round-trip),
`hodei-boards-core registry` y `mcp_stdio`), escenarios CLI sobre copias
temporales de los fixtures 2.x, migrado y 1.57.4 con categorias, la
verificación de procedencia de los fixtures, el `run_compat.py
oracle-selfcheck` del oráculo 1.57.4 y, si se pasa `--oracle-2x-bin`, un
diferencial estructural contra el binario oficial 2.0.0 (la evidencia anclada
lo ejecuta y exige PASS; sin ese binario el caso queda NOT_RUN y solo entonces
entra en `notRun`). Valida además que la matriz y el recibo comparten el mismo
conjunto exacto de casos y recuento (sin casos PASS en `notRun`) y que las
divergencias DIV-01..DIV-12 están declaradas en
`docs/compatibilidad-backlog-md-2x.md`.

El recibo registra `head`, `treeDirtyAtGeneration` (debe ser `false`), el
SHA-256 del binario candidato (`candidateBinSha256`) y el de los oráculos
usados (`oracleBin1xSha256`, `oracleBin2xSha256`).

Ningún caso se marca `PASS` sin haberse ejecutado en el runner. Lo que no se
ejecuta (vistas, servidor y visor Groma; diferencial 2.0.0 sin
`--oracle-2x-bin`; CLI de import/export XDG; esquema JSON v2; auto-upgrade
1.x→2.x; PipelineK completo; `cargo fmt --all -- --check` global y clippy) se
declara `NOT_RUN` en la matriz y en el recibo. La puerta de formato se
limita a los ficheros Rust tocados con
`rustfmt --check --edition 2021 --config skip_children=true` porque la base
`c1a655e1` tiene diffs previos de rustfmt ajenos.

# HDB-303 — Plataformas y guarda experimental

Evidencia de la tarea «Ampliar destinos según demanda demostrada»
en el host x86_64 de evidencia. Nada de lo no ejecutado se presenta
como PASS: lo que no tiene runner nativo queda NOT_RUN explícito.

- `receipt.json` — resumen por plataforma, guarda ejercitada,
  veredictos AC1/AC2 honestos y comandos de reproducción.
- `host-probe.txt` — sondeo verbatim del host/toolchain: por qué el
  cruce aarch64 no es viable aquí (sin sysroot glibc) y qué
  arquitecturas publica la base Debian del índice OCI.
- `amd64-exercise.json` — recibo del ejercicio real
  `packaging/run_platform_exercise.py` en linux/amd64 (16/16:
  build-once, paquete con sello de plataforma, instalación, MCP,
  SDK discover, rollback y desinstalación con centinela).

La política por plataforma vive en
[`packaging/platforms.json`](../../packaging/platforms.json); el
manifiesto de imagen multi-arquitectura, en
[`deploy/oci/multiarch.json`](../../deploy/oci/multiarch.json).

## Límites heredados y de confianza (declarados)

- **Confianza de la guarda (F1):** la guarda aplica la política
  estampada y firmada en el índice de candidata; quien posea la
  raíz de firma del publicador puede declarar `supported` sin
  prueba real. `nativeTest` es evidencia revisable por humanos, no
  una attestation de runner verificable criptográficamente. Texto
  completo en «Límite de confianza de la guarda» de
  [`packaging/README.md`](../../packaging/README.md) y en el
  docstring de `scripts/platform_guard.py`.
- **F2 (heredado de HDB-300, no corregido aquí):**
  `scripts/promote_channel.py` no verifica la firma cosign del
  índice de candidata antes de aplicar la guarda (solo exige que
  exista la capa de firma y que los blobs referenciados estén en
  el registro); la verificación criptográfica del índice la hace
  el consumidor en `scripts/verify_channel.py` (vía
  `scripts/verify_staging.py`). Corregirlo exige cablear la
  clave/`pin` de staging en la CLI de promoción.

# HDB-296 — Política de limpieza del staging

## Qué se conserva siempre

Mientras una versión de candidata tenga índice publicado en
`<prefijo>/index:<versión>`, GC **nunca** borra nada referenciado
por ese índice:

- El manifiesto del índice y sus dos capas (índice firmado y su
  bundle de firma) — son la declaración inmutable de la versión.
- El recibo build-once (HDB-279) referenciado.
- La raíz de confianza del ejercicio (clave pública y pin).
- Por cada artefacto: el blob del artefacto, su manifiesto de
  componente, la procedencia firmada, su bundle, el SBOM y, si
  existe, el bundle sobre los bytes del artefacto.
- La imagen OCI referenciada: manifiesto por digest y, transitivamente,
  su config y capas (así el `podman pull` por digest de un
  consumidor sigue funcionando tras cualquier GC).

Los índices no se borran en esta política: retirar una versión
completa es una decisión del operador (fuera de GC), porque el
índice es la evidencia de qué se publicó. Borrar un índice a mano
y luego ejecutar GC sí purgaría sus blobs; por eso GC no borra
índices jamás.

## Qué puede purgarse y cuándo

Solo blobs **no referenciados por ningún índice retenido**:
subidas huérfanas (un blob subido sin manifiesto que lo use, p.
ej. una publicación interrumpida antes del índice), blobs de
intentos abortados que nunca llegaron a referenciarse, o blobs
de versiones cuyo índice el operador retiró expresamente antes.

## Cómo se implementa (fail-closed)

`scripts/publish_staging.py gc` (principal publicador):

1. Enumera las etiquetas de `<prefijo>/index` — toda etiqueta
   presente es una versión retenida.
2. Descarga cada índice retenido y calcula el conjunto completo
   de digests referenciados, atravesando manifiestos de
   componente e imagen. Si **cualquier** índice retenido no puede
   leerse o parsearse, GC aborta sin borrar nada
   (`reason=gc-aborted`).
3. Enumera los blobs del almacenamiento del registro
   (`docker/registry/v2/blobs/sha256/<2>/<digest>/data` bajo el
   directorio montado) y borra por la API del registro
   (`DELETE /v2/<repo>/blobs/<digest>`, que exige el alcance
   `delete`) solo los no referenciados.

El consumidor (solo `pull`) no puede ejecutar GC: sin el alcance
`delete` el registro rechaza los borrados.

## Ejercicio (esta evidencia)

Un blob huérfano subido a `hdb296/meta` sin referencia fue el
único borrado (`deleted=1`); la candidata retenida volvió a
verificar completa como consumidor tras la purga
(`retained_candidate_survives_gc`). El negativo simétrico está
en el carril `publish-staging`
(`scripts/test_publish_staging.py`): misma secuencia contra un
registro efímero.

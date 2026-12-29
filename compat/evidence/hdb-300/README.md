# HDB-300 — Promover la edición local sin recompilar (rc → stable)

## Qué se entrega

El mecanismo de canales controlados sobre el staging local de
HDB-296, implementado de verdad y verificable:

- **Manifiesto de canal versionado** en el propio registro
  (`hdb296/channel`, tags inmutables `v<seq>` más punteros
  `rc`/`stable`/`current`): cada documento lleva los punteros
  `rc` y `stable` como digests del índice de candidata HDB-296,
  el historial append-only de movimientos y el registro de
  aprobaciones, y enlaza cada secuencia con la anterior por
  digest de manifiesto y hash del documento.
- **Promoción rc→stable sin recompilar**
  (`scripts/promote_channel.py`): el puntero `stable` pasa a
  ser exactamente el digest que ya apuntaba `rc`. Solo se
  escribe el movimiento con aprobación registrada
  (quién/cuándo/qué, en el registro del propio manifiesto),
  firma cosign sobre el documento del movimiento (patrón
  HDB-291, par efímero de ejercicio destruido tras firmar; la
  raíz de `security/signing/` no se toca) y notas de la
  versión. La candidata destino debe estar ensayada: índice
  presente en el registro, versión coincidente y recibo de
  build-once más procedencias/firmas/SBOM presentes.
- **Consumidor anónimo** (`scripts/verify_channel.py`): proceso
  nuevo con solo la credencial pull-only (nunca la del
  publicador; el carril rechaza esa credencial), proxy muerto
  y directorio limpio. Resuelve el canal, verifica la firma del
  documento y camina toda la cadena de movimientos, exige la
  aprobación registrada del puntero y descarga la candidata
  por digest a través del consumidor HDB-296
  (`verify_staging.py`: índice firmado, procedencias, SBOM y
  recibos). Para `stable` exige además versión final válida,
  sin sufijo prerelease ni de build.

## Comando reproducible (sin secretos)

```sh
python3 compat/evidence/hdb-300/run_promote_exercise.py
python3 scripts/test_promote_channel.py    # carril PipelineK "promote-channel"
python3 scripts/test_publish_staging.py    # regresión del carril HDB-296
cosign verify-blob --key compat/evidence/hdb-300/channel-trust-root.pub \
  --bundle compat/evidence/hdb-300/channel.json.bundle.json \
  --rekor-threshold=0 --timestamp-threshold=0 \
  compat/evidence/hdb-300/channel.json
```

El ejercicio publica cuatro candidatas sintéticas
(chart + genérico, firmadas por el carril real HDB-291 y
publicadas por el carril real HDB-296, los mismos sustitutos
del carril `publish-staging`) en un `registry:2` loopback
efímero y recorre: `init` con estable previa `0.1.0`,
`set-rc 0.2.0`, promoción a `stable` con digest idéntico,
`set-rc 0.3.0-rc.1` cuya promoción aborta, candidata final
`0.3.0` con bytes nuevos que sí promociona, y revocación que
restaura `0.2.0`. Cada paso se reverifica como consumidor.
Al terminar, el stack se para, las dos claves privadas
efímeras se destruyen y los documentos guardados se
reverifican offline (firma + cadena). [`receipt.json`](receipt.json)
registra los 43 checks con comandos exactos, sin secretos
(escaneo incluido).

## Negativos ensayados

- Promoción sin aprobación registrada → `approval-missing`.
- Promoción sin clave de firma utilizable →
  `signer-key-missing`, sin mover ningún puntero.
- Puntero a digest no ensayado (no publicado en el registro)
  → `candidate-not-tested`.
- Prerelease renombrado dentro del mismo paquete →
  `prerelease-rename-forbidden`: los bytes de `0.3.0-rc.1`
  siguen diciendo prerelease; hace falta la candidata final
  `0.3.0` con bytes y digest nuevos, y el ejercicio la
  promociona.
- Firma del movimiento alterada → el consumidor rechaza el
  canal (`channel-signature-invalid`) y el puntero `stable`
  no se mueve.
- Credencial de publicador en el carril consumidor →
  `publisher-credential`.

## Límites declarados

- **Releases de GitHub y npm externos: NOT_RUN.** No existen
  credenciales para ellos (declarado desde HDB-284 y vigente);
  los «canales controlados» de esta tarea son los punteros
  rc/stable sobre el staging local. La descarga anónima
  externa y la raíz de producción (KMS/OIDC u operador) quedan
  NOT_RUN.
- Las candidatas del ejercicio son sustitutos sintéticos
  firmados por los carriles reales 291/296; los bytes reales
  de binario/paquete HDB-283/SDK HDB-284 no se ejercitan aquí.
- Aprobador y claves son de ejercicio efímero
  (`exercise-approver@example.invalid`); en producción la
  aprobación y la raíz de firma serían las del operador.

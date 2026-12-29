# Firma de artefactos y procedencia (HDB-291)

Este directorio es la raíz de confianza versionada para verificar
artefactos de Hodei Boards **sin red**: la clave pública
`trust-root.pub` y su huella fijada en `trust-root.json`
(`public_key_sha256` + identidad del emisor declarada). Un
consumidor clona el repo en el commit que contiene estos ficheros,
ejecuta `scripts/verify_provenance.py` y obtiene, o bien la
verificación completa (digest del artefacto, manifiesto firmado
contra esta raíz, identidad y emisor), o bien un rechazo con
motivo estable. Ninguna clave privada vive en el repo: la
`--key` de emisión es siempre una ruta fuera del árbol, la lee
solo un subproceso `cosign` y nunca aparece en logs ni recibos.

## Emitir (operador, fuera de PipelineK)

```sh
python3 scripts/sign_artifacts.py \
  --artifact <artefacto> --artifact-kind release-binary \
  --build-receipt <recibo-hdb279.json> \
  --key <fuera-del-repo/cosign.key> \
  --pubkey security/signing/trust-root.pub \
  --pin security/signing/trust-root.json \
  --provenance-out <procedencia.json> --sbom-out <sbom.json>
```

La emisión es cerrada en este orden: raíz fijada y clave
derivada coincidente → puerta de vulnerabilidades (`cargo audit`
sin red sobre `Cargo.lock`; toda vulnerabilidad sin excepción
vigente en `vuln-exceptions.json` aborta, y una base de avisos
incompleta aborta en modo estricto) → SBOM SPDX por digest →
manifiesto de procedencia firmado con `cosign sign-blob` y
configuración de firma vacía (sin Fulcio, sin Rekor, sin TSA).
La firma es un bundle Sigstore JSON junto al manifiesto, más un
segundo bundle sobre los bytes del artefacto.

## Verificar (consumidor, offline)

```sh
python3 scripts/verify_provenance.py \
  --artifact <artefacto> --provenance <procedencia.json> \
  --signature <procedencia.json.bundle.json> --sbom <sbom.json>
```

## Raíz de ejercicio y raíz de producción

La raíz versionada la generó el ejercicio de HDB-291 con un par
efímero local: la clave privada se destruyó tras firmar la
evidencia y **no puede emitir nada más**. Sustituirla por la
raíz de producción —o por una identidad KMS/keyless OIDC— es
decisión del operador y está declarada `NOT_RUN` en la
evidencia: este host no tiene KMS ni OIDC ambiental utilizable
(comprobado por variables y herramientas). Rotar la raíz es
sustituir `trust-root.pub` + `trust-root.json` en un commit
deliberado; los artefactos firmados con la raíz anterior dejan
de verificar contra la nueva, que es exactamente el
comportamiento deseado ante un cambio de raíz.

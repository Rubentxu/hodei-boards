# Manifiesto de instalación por perfiles (KUBE-01, HDB-275)

[`install-manifest.json`](install-manifest.json) declara qué instala
cada perfil de entrega de Hodei Boards. La versión 1 del esquema
describía solo el perfil parcial servido por el binario; la versión 2
añade `profiles[]` separando **canal**, **versión**, **destino**,
**capacidades** y **requisito de red** por perfil. Los campos de primer
nivel de la versión 1 (`profile`, `capabilities`, `requires`,
`platformsOperated`, `platformsNotOperated`) se conservan intactos:
el runner de evidencia HDB-36 los consume y los cruza con la API.

El consumidor de cada campo nuevo es
[`validate_install_manifest.py`](validate_install_manifest.py)
(pruebas en `test_validate_install_manifest.py`). Ningún campo se
declara sin quien lo valida o lo consume.

## Perfiles

| Perfil | Canal | Destino | Red | Capacidades requeridas | Artefactos del lote |
|---|---|---|---|---|---|
| `local` | `candidate` | `local-prefix` vía `packaging/install.sh` | `none` | `browserApi`, `embeddedClient`, `mcpStdio` | binario (descriptor `packaging/install.sh`) y completados |
| `private` | `candidate` | `kubernetes-private` vía chart Helm | `cluster-internal` | `browserApi`, `embeddedClient` | chart Helm e imagen OCI (descriptor `Dockerfile.runtime`) |
| `team` | `dev` | `kubernetes-team` vía chart Helm | `public-tls` | `browserApi`, `embeddedClient`, `hostedHttpServer`, `hostedPostgresServer` | chart Helm e imagen OCI (descriptor `Dockerfile.runtime`) |

- **Canal ≠ versión.** `version` es la versión de producto (`0.1.0`),
  idéntica en manifiesto, `Cargo.toml` (`[workspace.package]`), chart
  (`appVersion`) y salida de `--version`. El canal (`dev`,
  `candidate`, `stable`) dice qué tan lejos está el perfil de poder
  etiquetarse estable; no forma parte de la versión y cambiar de canal
  no exige recompilar, pero sí pasar la puerta de estable.
- **Hoy ningún perfil es `stable`, y es honesto que no lo sea:**
  `local` y `private` son `candidate` porque faltan el tarball firmado
  y la instalación en clúster real (KUBE-06, KUBE-13); `team` es `dev`
  porque el servidor alojado no está compuesto todavía:
  `hostedHttpServer` y `hostedPostgresServer` se sirven en `false`
  (véase el estado del producto). Declararlos requeridos en `team` y
  servirlos en `false` es exactamente la señal que la puerta lee.
- **Capacidades opcionales** (`operator` en `private` y `team`):
  el perfil tolera su ausencia; nunca bloquean el canal. Las capacidades
  requeridas y opcionales son disjuntas y usan el vocabulario servido por
  `GET /api/capabilities` (seis claves).
- **Artefactos.** Cada artefacto declara `kind`, `descriptor` (ruta en
  el repo) y `sha256`. Para un fichero, el SHA-256 de su contenido;
  para un directorio, el SHA-256 de las líneas ordenadas
  `<sha256-del-contenido>  <ruta-relativa>`. El validador recalcula
  cada digest: una deriva entre manifiesto y árbol rompe la validación.

## Cruce por SHA (AC1)

El validador cruza la revisión de fuente por las superficies reales
del lote, sin red externa:

1. `--version` del binario construido: versión, revisión corta de
   12 hex (con `-dirty` si el árbol no estaba limpio) y perfil.
2. `GET /api/capabilities` del servidor local: misma `version` y
   `revision`, `servingProfile: local`, y mapa de capacidades y
   `requires` idénticos a la base declarada del manifiesto.
3. `discover` (`capabilities discover --json` o
   `GET /api/capabilities/discover`): `schemaVersion` igual a
   `discoverySchemaVersion` del manifiesto (1) y `profile: local`.
4. HEAD de Git del árbol validado: la revisión del binario y de la
   API deben ser su prefijo de 12 caracteres.

Comando reproducible (sin secretos; solo loopback si se pide la API):

```sh
cargo build --offline --release -p hodei-boards
BIN="$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/release/hodei-boards"
python3 deploy/validate_install_manifest.py --binary "$BIN"
python3 -m unittest deploy.test_validate_install_manifest
```

Con el servidor local en marcha se añaden
`--capabilities-url http://127.0.0.1:<puerto>/api/capabilities` y
`--discover-url http://127.0.0.1:<puerto>/api/capabilities/discover`
para cruzar también la API viva. La evidencia de HDB-275 queda en
`compat/evidence/hdb-275/receipt.json`, generada con un binario real.

## Puerta de estable (AC2)

Un perfil con canal `stable` es rechazado (salida 1) cuando:

- alguna capacidad requerida está ausente del mapa servido o llega en
  `false` (capacidad ausente), o
- la revisión es `unknown`, está marcada `-dirty`, no coincide con el
  HEAD esperado o no hay HEAD contra el que cruzarla (revisión
  desconocida).

El control negativo de la evidencia altera una copia temporal del
manifiesto (perfil `team` a `stable`, y revisión `unknown` con un
binario falso) y comprueba que el validador rechaza ambos casos. Los
mismos casos viven como pruebas unitarias comprometidas.

## Límites declarados

- El documento de `discover` **no transporta la revisión de fuente**:
  el cruce de esa superficie es por perfil, versión de esquema y
  mismo binario ejecutor, no por SHA propio. Añadirle la revisión es
  trabajo del catálogo de capacidades, no de este manifiesto.
- Los digests cubren los **descriptores del lote presentes en el
  repo** (script de instalación, completados, chart, receta OCI). Los
  artefactos construidos —tarball, digest de imagen OCI, firmas—
  aún no se producen (KUBE-05, KUBE-06, KUBE-09, KUBE-11); cuando
  existan, el manifiesto deberá declarar su digest de artefacto y el
  validador, cruzarlo. Esta tarea lo deja modelado por descriptor y
  lo declara, en vez de inventar digests futuros.
- No hay etapa de PipelineK para este validador todavía: la puerta
  ejecutable es el comando anterior y sus pruebas. Cablearla al
  carril local corresponde a la cadena de construcción (KUBE-05).

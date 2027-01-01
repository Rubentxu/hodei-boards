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
| `private` | `candidate` | `kubernetes-private` vía chart Helm | `cluster-internal` | `browserApi`, `embeddedClient` | chart Helm e imagen OCI (descriptor `Dockerfile`) |
| `team` | `dev` | `kubernetes-team` vía chart Helm | `public-tls` | `browserApi`, `embeddedClient`, `hostedHttpServer`, `hostedPostgresServer` | chart Helm e imagen OCI (descriptor `Dockerfile`) |

- **Canal ≠ versión.** `version` es la versión de producto (`0.1.0`),
  idéntica en manifiesto, `Cargo.toml` (`[workspace.package]`), chart
  (`appVersion`) y salida de `--version`. El canal (`dev`,
  `candidate`, `stable`) dice qué tan lejos está el perfil de poder
  etiquetarse estable; no forma parte de la versión y cambiar de canal
  no exige recompilar, pero sí pasar la puerta de estable.
- **Hoy ningún perfil es `stable`, y es honesto que no lo sea:**
  `local` y `private` son `candidate` porque el tarball local aún no
  tiene firma criptográfica (HDB-283 lo entrega con manifiesto de
  hashes y recibo build-once) y falta la instalación en clúster real
  (KUBE-13); `team` es `dev`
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
   `discoverySchemaVersion` del manifiesto (1), `profile: local` y
   `revision` idéntica a la de `--version`, la API y el HEAD. La
   revisión vive en ambos constructores del documento en el producto
   (`discover` y `discover_with_registry` en `capabilities.rs`) desde
   la misma constante de build que `--version`
   (`build_info::GIT_REVISION`); el render plano la muestra en la
   cabecera. Un documento sin revisión o con otra revisión no cruza:
   la validación falla, sin aceptación por vía indirecta.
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

El esquema exige además `requiredCapabilities` no vacío por perfil y
tipos de artefacto según el destino (`local`: `binary`/`completions`;
`private`/`team`: `helm-chart`/`oci-image`); cualquier desviación es
error de validación.

Un perfil con canal `stable` es rechazado (salida 1) cuando:

- alguna capacidad requerida está ausente del mapa servido o llega en
  `false` (capacidad ausente),
- la revisión es `unknown`, está marcada `-dirty`, no coincide con el
  HEAD esperado o no hay HEAD contra el que cruzarla (revisión
  desconocida), o
- la invocación carece de `--binary` o de documento externo de
  capacidades (URL o fichero): se exigen **ambos**; ningún PASS
  desnudo ni contra la base declarada del propio manifiesto acredita
  un canal `stable`. El modo baseline sin binario sigue existiendo
  para perfiles no `stable`, como modo declarado.

El control negativo de la evidencia altera copias temporales (perfil
`team` a `stable`, revisión `unknown` con un binario falso, documento
`discover` sin revisión y con revisión distinta) y comprueba que el
validador rechaza todos los casos. Los mismos casos viven como
pruebas unitarias comprometidas, junto con: `discover` inobtenible
habiéndose suministrado `--binary` (fallo explícito, nunca salto
silencioso), documento de capacidades sin revisión y `stable` sin
documento externo. Si se suministra `--binary`, obtener el documento
`discover` es obligatorio y un documento de capacidades/API sin
revisión falla el cruce.

## Límites declarados

- El chart de `deploy/helm/hodei-boards` implementa el perfil
  `private` (KUBE-10): un escritor, imagen por digest, volumen
  retenido y acceso por túnel, con esquema estricto de valores. La
  entrada `team` del manifiesto declara el perfil objetivo —su chart
  alojado, con Secret referenciado y exposición TLS, es un entregable
  posterior—; hoy el chart compartido rechaza las capacidades
  alojadas que `team` requiere, y el validador lo lee como la señal
  de su canal `dev`.
- El documento de `discover` transporta la revisión de fuente desde
  el producto (corrección HDB-275): el cruce por SHA es directo en
  las cuatro superficies. El campo es aditivo en el JSON; ningún
  consumidor previo se rompe por ignorarlo.
- Los digests cubren los **descriptores del lote presentes en el
  repo** (script de instalación, completados, chart, receta OCI).
  El paquete local instalable (tarball más directorio, manifiesto
  SHA-256 por fichero y recibo build-once embebido, sin firma
  criptográfica) lo produce `packaging/make_package.py` desde
  HDB-283 (KUBE-06) y se instala con
  `packaging/install.sh`; su digest de artefacto concreto depende
  de cada build y no se fija aquí: el manifiesto de despliegue
  declara el descriptor del instalador. Permanecen pendientes el
  digest de imagen OCI publicado, la firma criptográfica y la
  instalación en clúster real (KUBE-09, KUBE-11, KUBE-13); cuando
  existan, el manifiesto deberá declarar su digest de artefacto y
  el validador, cruzarlo.
- El consumo Linux verificado sin checkout ni toolchain Rust se
  resuelve por versión y plataforma en `packaging/distribution.json`
  y `packaging/distribution.py` (HDB-421): `staging` es un destino de
  prueba registrado (`kind=test-destination`, `published=false`,
  `announcesAvailability=false`) y `public` permanece pendiente y no
  autorizado (`reason=public-channel-pending`). Este manifiesto no
  declara URL pública ni digest de descarga pública; cuando una
  publicación se autorice, deberá declarar su digest de artefacto y
  el validador cruzarlo. El carril reutiliza el tarball y el recibo
  de HDB-283 sin recompilar y verifica identidad y procedencia contra
  material de confianza (ancla fuera de banda y raíz de firma fijada).
- No hay etapa de PipelineK para este validador todavía: la puerta
  ejecutable es el comando anterior y sus pruebas. Cablearla al
  carril local corresponde a la cadena de construcción (KUBE-05).

## Reversión y retirada

El manifiesto es declarativo: no despliega nada por sí mismo y
ningún perfil está en canal `stable`, así que no hay punteros de
canal publicados que retirar. La revisión añadida a `discover` es un
campo aditivo del JSON: revertirla solo devuelve el documento a su
forma anterior, sin migración de datos.

Para volver a la base v1, revierte los commits de HDB-275 en orden
inverso (del más reciente al más antiguo):

```sh
git log --oneline 869b8f0..HEAD        # commits de la tarea, en orden
git revert --no-edit <sha-reciente> <sha-siguiente> ... <sha-antiguo>
```

El revert deja exactamente la base previa:

- `deploy/install-manifest.json` vuelve a `manifestVersion: 1` con
  el perfil parcial único (sin `profiles[]` ni
  `discoverySchemaVersion`).
- Se retiran `deploy/validate_install_manifest.py`,
  `deploy/test_validate_install_manifest.py`, esta guía y
  `compat/evidence/hdb-275/receipt.json`.
- El documento `discover` deja de portar `revision` (los asserts de
  contrato revierten con el mismo cambio).

Verificación tras revertir:

```sh
cargo test --offline -p hodei-boards --test capability_discovery
cargo build --offline --release -p hodei-boards
# y el manifiesto vuelve a superar los asserts de la pierna
# install_manifest_partial_profile del runner HDB-36
# (compat/runner/hdb36_receipt.py) sobre la base v1.
python3 -c "import json; m=json.load(open('deploy/install-manifest.json')); \
  assert m['manifestVersion']==1 and m['profile']=='partial' and m['fullParityClaimed'] is False; \
  print('base v1 restaurada')"
```

Si en el futuro un perfil llegara a `stable`, retirarlo sería bajar
su canal en el manifiesto (o revertir el commit del canal) y
redistribuir el manifiesto anterior: el canal no forma parte de la
versión ni de los artefactos, así que la retirada no exige
recompilar ni tocar datos.

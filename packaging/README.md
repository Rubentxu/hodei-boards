# Empaquetado e instalación local (HDB-283, KUBE-06)

El paquete instalable se construye **solo** desde el carril
build-once (HDB-279): ningún paso recalcula una identidad de build en
paralelo. El recibo de build-once fija el SHA-256 del artefacto, el
SHA de `Cargo.lock`, la revisión de fuente y el suelo de glibc
(`glibc_required`, por inspección de símbolos, corroborada por sondas
de runtime cuando el recibo las registra).

## Construir el paquete

```sh
python3 scripts/build_once.py   # recibo en target/hdb279-receipt.json
python3 packaging/make_package.py \
    --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
    --receipt target/hdb279-receipt.json \
    --out /tmp/hodei-boards-0.1.0-<rev12>-linux-x86_64 \
    --tarball /tmp/hodei-boards-0.1.0-<rev12>-linux-x86_64.tar.gz
```

`make_package.py` falla si los bytes del binario no hashean al
SHA-256 del recibo, si `--version` no lleva la versión, revisión y
perfil del recibo, o si el recibo no es un build limpio `release`.
El paquete contiene:

- `bin/hodei-boards`: binario release de build-once.
- `share/hodei-boards/web/`: bundle web (también embebido en el
  binario; viaja como ficheros para auditoría e inspección).
- `share/hodei-boards/completions/`: completados bash/zsh/fish/PowerShell.
- `share/hodei-boards/legal/`: `LICENSE`, `NOTICE-web.md`, `Geist-OFL.txt`.
- `share/hodei-boards/utilities/`: `backup.sh`, `restore.sh`,
  `install.sh`, `uninstall.sh`, `rollback.sh` y este README.
- `build-receipt.json`: copia del recibo build-once.
- `package-manifest.json`: manifiesto con SHA-256 y tamaño por
  fichero, requisitos declarados (plataforma y glibc del recibo) y
  la identidad de build-once cruzada.

## Integridad: qué se verifica y qué no

**No hay firma criptográfica.** El repo no tiene infraestructura de
claves (el empaquetado de HDB-28 tampoco la tenía) y esta tarea no
inventa una ni simula una firma que no existe. La verificación
previa a la instalación fija la integridad celular por fichero:

1. SHA-256 y tamaño de cada fichero contra `package-manifest.json`;
2. coherencia del recibo embebido: su SHA-256 registrado en el
   manifiesto, su hash de artefacto igual al del binario empaquetado
   y al de `buildOnce.artifactSha256`, y versión/revisión/perfil
   coincidentes;
3. plataforma destino: triple del host y glibc del host frente a los
   requisitos declarados (del recibo build-once).

Si necesita un ancla externa, fije fuera del paquete el SHA-256 de
`package-manifest.json` que imprime `make_package.py` al construir.
Ninguna clave de prueba se genera ni queda en el repo ni en la
evidencia.

## Instalar sin root

```sh
sh packaging/install.sh /tmp/hodei-boards-0.1.0-<rev12>-linux-x86_64.tar.gz "$HOME/.local"
```

El paquete se verifica **antes** de tocar el prefijo: un fichero
modificado o una plataforma ajena (arquitectura o glibc insuficiente)
fallan sin crear ni modificar nada del prefijo. Solo tras verificar
se instala en `<prefijo>/versions/<versión>-<rev12>/` y
`<prefijo>/current` se repunta atómicamente (symlink nuevo +
`rename`); `<prefijo>/bin/hodei-boards` apunta a través de `current`,
así que `current` siempre resuelve a una versión completa. Reinstalar
la misma versión es idempotente si el contenido coincide.

El modo antiguo `install.sh <binario> [prefijo]` queda retirado: un
binario suelto no trae manifiesto ni recibo que verificar.

Ganchos de prueba de plataforma (simulación a través del instalador
real): `HDB283_SIMULATE_TARGET` y `HDB283_SIMULATE_GLIBC`.

## Volver a N−1 y desinstalar

```sh
ls "$HOME/.local/versions"
sh packaging/rollback.sh "$HOME/.local" 0.1.0-<rev-anterior>
sh packaging/uninstall.sh "$HOME/.local"
```

`rollback.sh` no reinstala nada: repunta `current` a una versión ya
instalada, tras comprobar que su `--version` coincide con la etiqueta.

`uninstall.sh` solo retira lo que el instalador posee (`versions/`,
`current`, `bin/hodei-boards`) y lista lo conservado. **Los proyectos
del usuario no se borran**: cada proyecto vive en su propia raíz
(`backlog/` + `.hodei-boards/`), fuera del prefijo de instalación, y
la desinstalación no los toca. La separación es la regla: nunca
instale sobre la raíz de un proyecto.

## Distribución Linux verificable sin compilar (HDB-421)

`packaging/distribution.py` es el carril de consumo: resuelve un
paquete por versión y plataforma y solo activa en un prefijo personal
tras verificar identidad y procedencia contra material de confianza.
No exige checkout ni toolchain Rust en la máquina destino; sí exige
`python3`, `sh` y `cosign` (verificación offline de la procedencia
firmada, el mismo contrato que `scripts/verify_provenance.py`).

Canales (`packaging/distribution.json`, `hdb421-channels/1`):

- **`staging`**: destino de prueba registrado (directorio local con
  `distribution-catalog.json`, tarball, procedencia firmada, raíz de
  confianza fijada y utilidades). `kind=test-destination`,
  `published=false`, `announcesAvailability=false`. Una prueba de
  staging **no** anuncia disponibilidad pública.
- **`public`**: pendiente y no autorizado (`state=pending`,
  `published=false`, `authorized=false`). `stage`, `resolve` e
  `install` con `--channel public` fallan cerrado con
  `reason=public-channel-pending`. No hay URL pública, Release ni npm.

Construir el destino de prueba (lado operador, con el tarball y su
procedencia firmada del mismo binario y recibo; no recompila nada):

```sh
python3 scripts/sign_artifacts.py --artifact <tarball> \
  --artifact-kind release-package-tarball --build-receipt <recibo> \
  --key <fuera-del-repo/cosign.key> --pubkey <trust-root.pub> \
  --pin <trust-root.json> --provenance-out <prov.json> \
  --bundle-out <prov.json.bundle.json> --sbom-out <sbom.json>
python3 packaging/distribution.py stage \
  --package-dir <paquete> --tarball <tarball> --destination <destino-prueba> \
  --provenance <prov.json> --signature <prov.json.bundle.json> \
  --sbom <sbom.json> --build-receipt <recibo> \
  --trust-pub <trust-root.pub> --trust-pin <trust-root.json> --channel staging
```

Consumir en la máquina Linux limpia (solo el directorio de destino;
sin checkout):

```sh
python3 distribution.py resolve --catalog distribution-catalog.json \
  --version <version> --platform linux/amd64 --channel staging
python3 distribution.py install --catalog distribution-catalog.json \
  --version <version> --platform linux/amd64 --channel staging \
  --prefix "$HOME/.local" \
  --expected-tarball-sha256 <sha256-del-recibo-de-entrega> \
  --trust-pub trust-root.pub --trust-pin trust-root.json \
  [--expected-manifest-sha256 <sha256>] [--expected-issuer <identidad>] \
  [--expected-installer-sha256 <sha256>]
```

Material de confianza (lo aporta el consumidor, nunca se lee del
catálogo): la huella fijada en `trust-root.json` debe coincidir con
`trust-root.pub`; la procedencia firmada de ese tarball se verifica
offline con `cosign verify-blob` (umbrales Rekor/TSA a 0), emisor y
`source_sha` deben coincidir, y el SHA-256 del tarball debe igualar el
ancla fuera de banda. Después se cruzan manifiesto, recibo y versión
(identidad) y `install.sh` recibe `HDB421_EXPECTED_MANIFEST_SHA256`
para activar exactamente los bytes verificados. Un tarball alterado,
una procedencia o firma alterada, otra raíz, otra arquitectura o una
glibc insuficiente fallan antes de tocar el prefijo y dejan intacta
la versión activa. La vuelta a N−1 y la desinstalación son las mismas
`rollback.sh` / `uninstall.sh` del destino de prueba, que también
viajan en él.

**Límite de arranque:** las utilidades que viajan en el destino
(`install.sh`, `rollback.sh`, `uninstall.sh`, `distribution.py`) no
están cubiertas por la procedencia firmada del tarball; su SHA-256 se
registra en el catálogo y se imprime, y `--expected-installer-sha256`
permite fijar el instalador fuera de banda. La procedencia firmada
cubre el tarball (y con él manifiesto, recibo y binario). La raíz de
confianza versionada en `security/signing/` es la raíz de ejercicio de
HDB-291 (clave privada destruida): un destino nuevo debe firmarse con
una clave de operador y fijar su propia raíz; la raíz de producción
sigue declarada `NOT_RUN`.

## Requisitos declarados

Los fija el manifiesto de cada paquete desde el recibo build-once:
sistema linux, arquitectura x86_64, triple
`x86_64-unknown-linux-gnu`, glibc `>= glibc_required` del recibo y su
base de detección, `python3 >= 3.8` para la verificación del
instalador (y de backup/restore), sin red. Otras plataformas quedan
fuera de lo operado hasta tener evidencia propia; el instalador las
rechaza por el chequeo de triple.

## Plataformas y canales (HDB-303)

La política por plataforma vive en
[`platforms.json`](platforms.json) (`hdb303-platforms/1`): por cada
plataforma declara su paquete, su triple y requisitos
(glibc/Python/red), su estado, su runner nativo y prueba nativa, y
su requisito de firma. `make_package.py` estampa esa declaración en
el `package-manifest.json` de cada paquete (emparejada por el triple
del recibo build-once; un triple no declarado aborta), y
`scripts/publish_staging.py` estampa la misma política en el índice
firmado de candidata (HDB-296). Decisiones de esta tarea:

- **Orden de prioridad de expansión:** primero Linux arm64 nativo;
  después macOS o Windows según la demanda demostrada de usuarios.
  `linux/amd64` ya está soportada y no entra en la cola.
- **Qué significa «anunciada»:** una plataforma solo se anuncia
  (`supported`) con runner nativo **y** prueba de
  instalación+MCP+SDK+retirada en verde registrada
  (`nativeTest.result = PASS` con evidencia). Un build cruzado o
  una ejecución bajo QEMU nunca cuentan como prueba nativa.
- **Guarda de canal (AC2):** todo movimiento que escriba el puntero
  `stable` (`init`/`promote`/`revoke` en
  `scripts/promote_channel.py`, y la verificación de consumo en
  `scripts/verify_channel.py`) exige que las plataformas declaradas
  por la candidata sean todas `supported` con prueba nativa
  registrada. La guarda rechaza en stable toda plataforma cuya
  política estampada firmada no sea `supported` con prueba
  registrada (`experimental`, no anunciada o `supported` sin
  prueba) y aborta antes de mover ninguna etiqueta; en `rc` sí
  puede circular. Los índices anteriores a HDB-303 (sin snapshot)
  son la baseline linux/amd64 y siguen pasando.
- **Límite de confianza de la guarda:** la guarda aplica la política
  estampada y firmada en el índice de candidata; rechaza en stable
  toda plataforma cuya política estampada firmada no sea `supported`
  con prueba registrada; la corrección de esa declaración es
  responsabilidad del firmante. Quien posea la raíz de firma del
  publicador puede declarar `supported` sin prueba real y la guarda
  lo aceptará. `nativeTest` es evidencia revisable por humanos, no
  una attestation de runner verificable criptográficamente: la
  guarda comprueba `result == PASS`, una referencia de evidencia no
  vacía y, si la ruta declarada es relativa al repo y el repo está
  disponible, que el fichero de evidencia existe en el repo; no
  comprueba que esa evidencia proceda de una ejecución nativa real
  en esa plataforma. Si la evidencia declarada no es una ruta
  relativa al repo (ruta absoluta, URL o texto libre), no se
  comprueba su existencia: ese límite se declara aquí en vez de
  forzar un chequeo no resoluble. Sin esta declaración, la guarda
  no debe presentarse como garantía.
- **Firma por plataforma:** no hay firma de producción para ninguna
  plataforma. En `linux/amd64` existe el carril efímero de ejercicio
  HDB-291/296/300 (cosign; clave fuera del repo, destruida tras el
  ejercicio) para el índice de staging y la promoción, y la
  integridad del paquete se fija por manifiesto SHA-256 + recibo
  build-once. Para el resto de plataformas se declara expresamente
  «sin firma de producción».
- **Estado hoy (host x86_64, sin hardware ajeno):** `linux/amd64`
  soportada (prueba nativa en
  `compat/evidence/hdb-303/`); `linux/arm64` experimental (sin
  runner nativo; el cruce GNU no es viable aquí sin sysroot glibc
  aarch64 — detalle en la evidencia); `macos/arm64` y
  `windows/amd64` no anunciadas. Imagen OCI multi-arquitectura:
  `deploy/oci/multiarch.json` (amd64 soportada; arm64 preparada con
  su digest base, build NOT_RUN).
- **Procedimiento reproducible por plataforma:**
  `python3 packaging/run_platform_exercise.py --triple <triple>`
  ejecuta build-once → paquete → instalación → MCP → SDK
  (documento discover) → rollback → desinstalación con proyecto
  centinela. Si el triple pedido no es el del host, escribe un
  recibo NOT_RUN y sale con código 3 sin construir: es el chequeo
  a correr tal cual en un runner nativo futuro.

## Pruebas

```sh
python3 packaging/test_release_package.py
python3 packaging/test_distribution.py
python3 compat/evidence/hdb-283/run_package_exercise.py
```

El ejercicio de evidencia (máquina limpia: prefijo vacío, dos
versiones construidas, negativos de byte alterado y plataforma,
rollback a N−1 y desinstalación con proyecto centinela) queda en
`compat/evidence/hdb-283/` con su recibo.

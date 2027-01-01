# Perfiles de instalación y soporte

Esta página dice, por perfil, qué se instala, qué comando real lo
instala, cómo se crea la primera tarea en menos de cinco minutos y
cómo se vuelve a la versión anterior (N−1) o se desinstala.

Los tres perfiles existen hoy en canal `candidate` o `dev`
([manifiesto de instalación](../deploy/install-manifest.md)): ninguno
es `stable` todavía, y esta página no lo disfraza. Los canales de
publicación externa (descarga como Release y registro npm) están
**pendientes de publicar**: no hay ningún enlace ni botón hacia
ellos hasta que existan de verdad. La descarga local controlada es
el paquete de `packaging/`; los punteros `rc`/`stable` de promoción
viven en el registro de staging del operador (HDB-300) y no son una
descarga pública.

| Perfil | Qué instala | Canal | Red |
| --- | --- | --- | --- |
| Local privado | Paquete tarball en un prefijo sin root (`install.sh`) | `candidate` | Ninguna |
| Kubernetes privado | Chart Helm `profile: private`, imagen OCI por digest, PVC retenido | `candidate` | Solo clúster (túnel) |
| Equipo en Kubernetes | Chart Helm `profile: team`, proceso `serve-team` con TLS | `dev` | TLS pública (Gateway opcional) |

Informe rápido de cualquier perfil:
`hodei-boards doctor --support` imprime un paquete redactado
(versiones, plataforma/glibc, rutas del proyecto y de la
configuración, conteos y salud de canales) seguro para adjuntar a
una incidencia: nunca incluye títulos ni cuerpos de tareas,
nombres de fichero del corpus ni valores de secretos.

El `doctor` clásico (sin `--support`) **no** es un paquete
redactado: es salida local de revisión y muestra a propósito IDs
duplicados, rutas de ficheros y motivos de bloqueo para que
puedas repararlos en tu máquina. Solo las líneas de referencia
del corpus y los errores de reparación/diagnóstico pasan por el
redactor de credenciales; eso no convierte la salida completa en
material seguro para pegar tal cual en una incidencia. El redactor
clasifica las claves por su significado (un solo criterio para
todas las formas: una palabra, espaciada, JSON, con `=` o con `:`)
y enmascara hasta el fin de la línea tras una clave credencial,
con dos puntos o sin separador: el texto legítimo posterior en esa
misma línea de referencia se pierde antes que arriesgar el valor.
Los nombres sin stem credencial ni sufijo `auth` (por ejemplo
`pwd=` o `session=`) no se reconocen: su valor pasa intacto al
doctor clásico. Es una limitación declarada del clasificador,
verificada con `pwd=SECRET`, no un cierre. Para adjuntar a una
incidencia usa únicamente `doctor --support`.

## 1. Local privado (una persona, un proyecto)

**Qué instala.** El paquete instalable (HDB-283): binario release,
bundle web, completados, licencias y utilidades, con manifiesto
SHA-256 por fichero y recibo build-once (HDB-279) embebidos.
`packaging/install.sh` verifica integridad, recibo y plataforma
(arquitectura y glibc) **antes** de tocar el prefijo, instala en
`<prefijo>/versions/<versión>-<rev12>/` y repunta `current`
atómicamente. Sin root y sin red. Requisitos declarados: Linux
x86_64 (`x86_64-unknown-linux-gnu`), glibc ≥ la del recibo,
`python3` y `sh` para la verificación, y `cosign` para verificar
offline la procedencia firmada en el carril de consumo (HDB-421,
[`packaging/README.md`](../packaging/README.md)). El paquete no lleva
firma embebida: su integridad se fija con hashes y el carril de
distribución ancla el tarball y su procedencia firmada contra material
de confianza.

**Consumo verificado sin checkout ni Rust (HDB-421).** El tarball
público sigue pendiente y no hay canal público autorizado: `resolve` e
`install` con `--channel public` fallan cerrado
(`reason=public-channel-pending`). El único destino registrado es el
destino de prueba de staging (`kind=test-destination`,
`published=false`, `announcesAvailability=false`); una prueba de
staging no anuncia disponibilidad pública. En el directorio del
destino de prueba (trae `distribution.py`, `install.sh`, `rollback.sh`
y `uninstall.sh`), sin checkout y sin toolchain Rust:

```sh
python3 distribution.py resolve --catalog distribution-catalog.json \
    --version <versión> --platform linux/amd64 --channel staging
python3 distribution.py install --catalog distribution-catalog.json \
    --version <versión> --platform linux/amd64 --channel staging \
    --prefix "$HOME/.local" \
    --expected-tarball-sha256 <sha256-anclado-fuera-de-banda> \
    --trust-pub trust-root.pub --trust-pin trust-root.json
export PATH="$HOME/.local/bin:$PATH"
hodei-boards --version
```

`install` verifica la huella de la raíz fijada, la procedencia firmada
del tarball (offline con `cosign verify-blob`), la identidad
(versión/revisión/plataforma de manifiesto y recibo) y el ancla
`--expected-tarball-sha256` antes de activar; después `install.sh`
revalida el manifiesto con `HDB421_EXPECTED_MANIFEST_SHA256`. Un
paquete alterado, una procedencia o raíz ajena, otra arquitectura o
glibc insuficiente fallan dejando intacta la versión activa.

**Preparar el paquete y el destino de prueba (operador, no es la ruta
del consumidor).** El tarball publicado está pendiente, así que el
operador construye el paquete desde un checkout y firma su tarball
para el destino de prueba (comandos completos en
[`packaging/README.md`](../packaging/README.md)):

```sh
python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)"
python3 packaging/make_package.py \
    --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
    --receipt target/hdb279-receipt.json \
    --out /tmp/hodei-boards-paquete \
    --tarball /tmp/hodei-boards-paquete.tar.gz
```

Si el paso de build-once falla con `lock-cache-mismatch`, el
directorio de destino de Cargo compartido trae una marca de otra
revisión: repite con un destino dedicado
(`CARGO_TARGET_DIR="$PWD/target-propio"`). Si `make_package.py`
rechaza el binario, casi siempre es porque el árbol no estaba
limpio o el recibo no es el de ese binario.

**Primera tarea en menos de cinco minutos.** La guía completa y
ejercitada está en
[el ejemplo reproducible de cinco minutos](ejemplo-cinco-minutos.md)
(también como
[`ejemplo-cinco-minutos.sh`](ejemplo-cinco-minutos.sh), que cronometra
cada paso). En resumen:

```sh
mkdir demo && cd demo
hodei-boards init "Demo" --defaults --no-git
hodei-boards task create "Primera tarea de ejemplo" \
    --ac "La tarea aparece en task list"
hodei-boards task list
```

`--no-git` crea un proyecto solo de ficheros, sin exigir un
repositorio Git; quítalo dentro de un repo si quieres commits
automáticos después (la configuración por defecto no auto-commitea
por sorpresa).

**Agente por MCP stdio.** El servidor MCP se habla por stdio, no
por URL: se genera su configuración por cliente con el comando real
(HDB-290) y el cliente del agente la usa para lanzar el binario:

```sh
hodei-boards mcp config --client claude --cwd "$PWD" \
    --output "$HOME/.config/hodei-boards-mcp.json"
# Pega el contenido de ese fichero en la configuración MCP de tu
# cliente (Claude, Cursor o VS Code; --client acepta generic,
# claude, cursor, qwen, vscode o codex). Borrar el fichero no
# borra datos.
```

**Perfiles personales y aplicación reversible (HDB-433).** Con
`mcp config --detect` se listan los perfiles personales conocidos
(Claude Code, Codex, Qwen y Cursor; VS Code queda solo por ruta
explícita) sin leer su contenido. Sobre un fichero existente,
`--in-place <ruta>` previsualiza (`--preview`, con sha256 y diff),
aplica y deshace (`--undo`) solo la entrada propia, preservando
las demás claves, servidores y comentarios; repetir la aplicación
es un no-op y `--if-match-sha256` rechaza cambios concurrentes.
La entrada nunca lleva token permanente ni URL: lanza el binario
por stdio, y la ruta dentro del proyecto fijado se rechaza siempre.

**Volver (N−1) y desinstalar.**

```sh
ls "$HOME/.local/versions"
sh rollback.sh "$HOME/.local" 0.1.0-<rev-anterior>   # en el destino de prueba
sh uninstall.sh "$HOME/.local"
```

`rollback.sh` y `uninstall.sh` viajan en el destino de prueba de
HDB-421 y en `<prefijo>/versions/<etiqueta>/share/hodei-boards/utilities/`
del propio paquete instalado. `rollback.sh` no reinstala nada: repunta
`current` a la versión ya instalada tras comprobar su `--version`.
`uninstall.sh` retira solo lo que el instalador posee; tus proyectos
viven fuera del prefijo y no se tocan. La política completa está en
[la política N−1](politica-n-1.md).

**Instancia local única (`open`) y servicio por usuario.** Para
abrir el proyecto en el navegador sin lanzar servidores en
competencia, usa `open` en lugar de `browser` cuando quieras la
instancia verificada:

```sh
hodei-boards open                 # primer plano; imprime la URL
hodei-boards open --no-open       # para scripts: nunca abre un navegador de escritorio
hodei-boards open --idle-seconds 600   # apaga tras 10 min sin peticiones (defecto: 300 s; 0 desactiva)
```

La primera apertura de un ámbito sirve en primer plano con cierre
ordenado. Una segunda apertura desde cualquier carpeta reutiliza
la instancia en marcha tras comprobarla por un socket privado del
usuario (directorio `0700`, socket `0600`); abrir desde una
carpeta sin proyecto reutiliza la instancia en marcha, y si la
instancia sirve otro ámbito resuelto, la segunda apertura lo dice
y no abre un segundo servicio. Si el puerto está ocupado por otro proceso, `open` lo
rechaza nombrando el conflicto y jamás abre ni delega en el
servicio ajeno: elige otro `--port`. En modo proyecto, al cerrar
por inactividad (un stream de wake abierto cuenta como cliente
presente) o por señal, el trabajo pendiente permanece en los almacenes
durables (cursor de wake y estado del daemon); en modo workspace
(`open --file`) el apagado es solo por señal. La siguiente
apertura retoma sin duplicar. Con el hogar vacío (sin proyecto ni
catálogo personal) `open` ofrece crear (`init --personal`, sin Git
ni red y sin escribir en el directorio de lanzamiento), abrir o
conectar una copia remota antes de servir el asistente.

El servicio de fondo por usuario es el daemon existente; su
alias corto refleja el estado real del socket privado:

```sh
hodei-boards service status       # sale con error si está parado: nunca finge éxito
hodei-boards service start        # arranque bajo demanda; no instala nada
hodei-boards service stop
hodei-boards daemon install-service   # modo persistente voluntario (unit systemd de usuario, sin root)
```

El modo persistente es reversible sin root retirando la unit de
usuario; pararlo con `service stop` no borra estado ni proyectos.
`browser` a secas conserva su comportamiento directo anterior
(sin instancia única ni apagado por inactividad).

## 2. Kubernetes privado (un escritor, acceso por túnel)

**Qué instala.** El chart [`deploy/helm/hodei-boards`](../deploy/helm/hodei-boards/)
con `profile: private`: una réplica (`Recreate`), imagen OCI fijada
por digest, volumen `ReadWriteOncePod` retenido, servicio
`ClusterIP` y `NetworkPolicy` sin reglas. El operador entra con
`kubectl port-forward`. El procedimiento completo, con la
construcción de la imagen y la validación local del chart, está en
[`deploy/oci/README.md`](../deploy/oci/README.md).

**Instalación copiable** (primera vez, sobre un volumen vacío; el
arranque inicializa el proyecto solo porque se pide con
`bootstrap=true`):

```sh
python3 deploy/helm/validate_chart.py
REPOSITORY='<registro>/<ruta>'            # sin etiqueta ni esquema
DIGEST='sha256:<64 hex del manifiesto>'   # digest verificado
helm install hodei-boards deploy/helm/hodei-boards \
  --namespace hodei-boards --create-namespace \
  --set image.repository="$REPOSITORY" --set-string image.digest="$DIGEST" \
  --set bootstrap=true
kubectl -n hodei-boards port-forward svc/hodei-boards 6420:6420
curl -fsS http://127.0.0.1:6420/readyz
```

**Primera tarea.** Crea el proyecto y la primera tarea con el
perfil local (abajo el respaldo) y restaura el proyecto en el
volumen antes de instalar con `bootstrap=false` y
`--set persistence.existingClaim=<claim>`, o arranca vacío con
`bootstrap=true` y crea las tareas después contra la API local a
través del túnel. En ambos casos los datos viven en
`/var/lib/hodei-boards` del pod. Respaldo y recuperación:
`packaging/backup.sh` / `packaging/restore.sh`.

**Volver (N−1) y desinstalar.** `helm rollback` vuelve a la
revisión anterior del release con su digest anterior; el PVC se
conserva tras `helm uninstall` (anotación `helm.sh/resource-policy:
keep`), así que desinstalar no borra los datos. Detalle y límites
en [la política N−1](politica-n-1.md).

## 3. Equipo en Kubernetes (servidor autorizado con TLS)

**Qué instala.** El mismo chart con `profile: team`
([`values-team.yaml`](../deploy/helm/hodei-boards/values-team.yaml),
HDB-293): el proceso `serve-team` (API alojada y navegador con
puerta de autorización) tras TLS en el puerto 6420, administración
solo en loopback del pod (6421, sin Service), una réplica y un
único Secret del operador referenciado por nombre (identidades,
certificado TLS y política Cedar). La capa PostgreSQL externa está
declarada pero aún no cableada en este proceso (`enabled: false`).

**Instalación copiable.** Este perfil no tiene bootstrap en el
chart: el operador restaura antes el checkout del proyecto en el
volumen y crea el Secret; después instala. El inicializador
compartido (`hodei-boards serve-team --plan` / `--init --data-dir`,
HDB-423) aprovisiona un volumen gestionado vacío y sin Git (espacio,
primer proyecto, política mínima e identidad inicial con secreto
externo de un uso); el chart aún no lo invoca (HDB-428).

```sh
kubectl -n hodei-boards create secret generic hodei-boards-team \
  --from-file=identities=<fichero-de-digests> \
  --from-file=tls.crt=<cadena-tls> --from-file=tls.key=<clave-tls> \
  --from-file=policy.cedar=<politica.cedar>
helm install hodei-boards deploy/helm/hodei-boards \
  --namespace hodei-boards --create-namespace \
  -f deploy/helm/hodei-boards/values-team.yaml \
  --set image.repository="$REPOSITORY" --set-string image.digest="$DIGEST" \
  --set team.existingSecret=hodei-boards-team \
  --set team.account=<cuenta> --set team.source=<fuente> \
  --set team.projectId=<segmento> --set team.publicHost=<host-publico>
```

**Primera tarea.** Con el proyecto restaurado en el volumen, las
tareas se crean contra la API autorizada (o con la CLI remota
autenticada, `hodei-boards remote`, HDB-287). El secreto inicial de
un uso y el de administración son referencias externas: el inicial
se rechaza en cuanto se consume o caduca en todas las superficies y
modos de servicio, incluido el arranque explícito sobre el volumen
gestionado; después hacen falta credenciales durables (las
invitaciones de colaboradores son HDB-430). El `browser` local
monousuario está rechazado en este perfil a propósito: el proceso
`serve-team` es el único que sirve el navegador con puerta. Si un
agente necesita MCP, en el perfil de equipo no hay MCP stdio en el
pod; conecta el agente en local contra el proyecto (perfil 1) o
contra la API del equipo según la superficie que tengas desplegada.

**Volver (N−1) y desinstalar.** Igual que el perfil privado:
`helm rollback` a la revisión anterior y `helm uninstall` conserva
el volumen. Rotar credenciales no exige reinstalar: se sustituye el
contenido del Secret y `kubectl rollout restart` reinicia el pod.

## Soporte e incidencias

- **Incidencias ordinarias:** se abren en las incidencias del
  repositorio (el remoto admite issues públicos, comprobado al
  escribir esta página). Usa la
  [plantilla de incidencia](../.github/ISSUE_TEMPLATE/incidencia.md)
  y adjunta la salida de `hodei-boards doctor --support`: trae
  versión, plataforma/glibc, rutas, conteos y salud de canales ya
  redactada.
- **Nunca pegues** tokens, contraseñas, ficheros de credenciales ni
  contenido de tareas (títulos, cuerpos o nombres de fichero) en
  una incidencia. El paquete de soporte no los incluye por
  construcción; si lo copias a mano desde otra salida (en
  particular del `doctor` clásico, que no es un paquete redactado),
  revísalo antes.
- **Vulnerabilidades:** no las publiques en una incidencia abierta.
  Sigue [`SECURITY.md`](../SECURITY.md), que declara el canal
  disponible hoy y el procedimiento preparado.
- **Descarga pública (Release y npm): pendiente.** Hasta que esos
  canales existan, la única descarga soportada es el paquete local
  de esta página. Por eso aquí no hay botones de descarga externa:
  aparecerán cuando el canal exista.

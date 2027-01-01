# Ejemplo reproducible de cinco minutos

De cero a primera tarea con agente conectado, siguiendo solo esta
página. El mismo recorrido está como script ejecutable
([`ejemplo-cinco-minutos.sh`](ejemplo-cinco-minutos.sh)): ejecuta
estos mismos pasos (instalar, comprobar versión, crear proyecto,
crear la primera tarea, generar la configuración MCP y probar el
handshake, y verificar con `task list` + `doctor --support`),
falla en el primer paso que no sale e imprime el tiempo grueso
(segundos enteros) de cada paso. El cronometraje fino (milisegundos)
de la evidencia lo mide el runner Python de
`compat/evidence/hdb-302/`, no este script; la equivalencia de pasos
se demuestra re-ejecutando el `.sh` tal cual está publicado (ver
«Tiempos»):

```sh
sh docs/ejemplo-cinco-minutos.sh <paquete.tar.gz>
```

El ejemplo parte de que ya tienes el paquete en la mano (el
tarball publicado está pendiente y el canal público no está
autorizado; hoy el operador lo construye desde un checkout y lo
publica en un destino de prueba de staging verificado, como muestra
el [perfil local](perfiles.md)). Todo ocurre
en un directorio de trabajo temporal: el prefijo de instalación y
el proyecto de ejemplo no tocan tu `$HOME` ni tus proyectos. Sin
telemetría: los tiempos se miden en local, paso a paso.

## Paso 1 — Instalar el paquete (prefijo limpio)

```sh
sh packaging/install.sh <paquete.tar.gz> /tmp/hodei-boards-ejemplo/prefix
export PATH="/tmp/hodei-boards-ejemplo/prefix/bin:$PATH"
hodei-boards --version
# hodei-boards 0.1.0 (revision <rev12>, profile release)
```

El instalador verifica hashes, recibo build-once y plataforma
(arquitectura/glibc) antes de tocar el prefijo; si algo no cuadra,
falla sin instalar nada y dice el motivo
(`HDB283-FAIL reason=...`). Necesita `python3`. El binario queda en
`prefix/bin/hodei-boards` a través de `prefix/current`: por eso el
`export PATH` va en el mismo ejemplo, sin él la shell no encuentra
el comando.

## Paso 2 — Crear el primer proyecto

```sh
mkdir -p /tmp/hodei-boards-ejemplo/demo && cd /tmp/hodei-boards-ejemplo/demo
hodei-boards init "Demo cinco minutos" --defaults --no-git
```

`init` es no interactivo: el nombre es obligatorio. `--no-git`
crea un proyecto solo de ficheros (sin repo Git); dentro de un repo
puedes omitirlo. Quedan `backlog/` (configuración, tareas, docs,
decisiones, borradores) en el directorio actual.

## Paso 3 — Crear la primera tarea

```sh
hodei-boards task create "Primera tarea de ejemplo" \
    --ac "La tarea aparece en task list"
hodei-boards task list
```

Verás la tarea creada y su ID. Todo se escribe en Markdown local,
sin red y sin cuenta.

## Paso 4 — Conectar un agente por MCP stdio

El MCP de Hodei Boards es **stdio**: no hay URL que abrir ni puerto
que memorizar. Se genera la configuración que tu cliente (Claude,
Cursor, VS Code o genérico) usa para lanzar el binario fijado a
este proyecto:

```sh
hodei-boards mcp config --client claude --cwd "$PWD" \
    --output /tmp/hodei-boards-ejemplo/mcp.json
cat /tmp/hodei-boards-ejemplo/mcp.json
```

El documento lleva la ruta absoluta del binario instalado y
`--cwd` con la raíz del proyecto: sin shell y sin secretos. Pégalo
en la configuración MCP de tu cliente. El script del ejemplo
además prueba el handshake de verdad (initialize +
notifications/initialized + tools/list) lanzando el servidor desde
esa configuración y espera `protocolVersion 2025-06-18` con su
lista de herramientas.

## Paso 5 — Verificar y diagnosticar

```sh
hodei-boards task list
hodei-boards doctor --support
```

`task list` relee tu tarea. `doctor --support` imprime el paquete
redactado para incidencias: versión, plataforma/glibc, rutas del
proyecto y la configuración, conteos por tipo de registro, salud
del corpus (solo conteos) y canales locales. Busca
`counts.tasks: 1` y `corpus.healthy: true`. No incluye títulos,
cuerpos ni secretos, así que puedes adjuntarlo tal cual a una
[incidencia](perfiles.md#soporte-e-incidencias).

## Dónde se atasca un tercero (observado al ejercitarlo)

Al ejercitar este ejemplo en un entorno limpio aparecieron estos
posibles abandonos; la guía ya los corrige en el texto:

| Atasco típico | Síntoma | Ajuste en esta guía |
| --- | --- | --- |
| El comando no se encuentra tras instalar | `hodei-boards: command not found` | El paso 1 exporta `prefix/bin` en la misma sesión y verifica con `--version` |
| Solo tienes el binario suelto | El instalador no tiene manifiesto que verificar | La guía parte del paquete (tarball/dir con manifiesto), no del binario suelto; el modo binario está retirado desde HDB-283 |
| `init` se niega o pide nombre | «Project name is required…» o falta repo Git | Nombre entrecomillado siempre y `--no-git` para un primer proyecto sin repo |
| Build-once con destino compartido sucio | `lock-cache-mismatch` | Destino dedicado (`CARGO_TARGET_DIR` propio) al construir el paquete; ver [perfil local](perfiles.md#1-local-privado-una-persona-un-proyecto) |
| Esperar una URL de MCP | No hay nada que abrir en el navegador | El paso 4 lo dice explícitamente: stdio, configuración por fichero, sin URL |
| La configuración MCP no apunta a `prefix/bin` | Apunta a `versions/<etiqueta>/bin/hodei-boards` (ruta canonizada) | Es el mismo binario instalado, resuelto; al hacer rollback con `current` conviene regenerar la configuración para fijar la etiqueta activa |
| Adjuntar la salida equivocada a una incidencia | Filtra tareas o secretos | Paso 5: se adjunta `doctor --support`, redactado por construcción |

## Tiempos

El script imprime el tiempo grueso (segundos enteros) de cada paso
del tercero y el total; el cronometraje fino por paso (milisegundos)
es del runner de evidencia (`run_thirdparty_exercise.py`), que
reproduce estos pasos con mediciones `perf_counter`. La
construcción del paquete (solo si partes de un checkout sin
paquete) se mide aparte como «setup»: pertenece a quien publica el
artefacto, no al primer uso. La evidencia cronometrada de este
ejercicio, con tiempos por paso y entorno limpio, queda en
`compat/evidence/hdb-302/`, incluido el resultado de re-ejecutar
este script tal cual está publicado (`published_example_script` en
el recibo, con su línea `EJEMPLO-PASS`).

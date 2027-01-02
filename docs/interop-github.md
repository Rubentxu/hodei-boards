# Interoperación con GitHub Issues

`hodei-boards interop github preview|apply` importa y exporta tareas
desde un repositorio de GitHub sin servidor propio (HDB-377). La
autoridad sigue siendo el proyecto local: importar nunca convierte
los Issues en autoridad, y nada se aplica sin una vista previa que lo
muestre antes o en la misma ejecución `apply --dry-run`.

## Uso

```text
hodei-boards interop github preview --repo dueno/repo
hodei-boards interop github apply   --repo dueno/repo
hodei-boards interop github apply   --repo dueno/repo --direction export --task TASK-1
hodei-boards interop github preview --repo dueno/repo --direction export --json
```

- `preview` no escribe nada: ni tareas, ni el estado local, y en el
  remoto solo hace peticiones `GET`. `apply --dry-run` es exactamente
  `preview`.
- `--direction import` (defecto) lleva los Issues a tareas;
  `--direction export` lleva las tareas candidatas a Issues. Son
  candidatas a exportar las tareas vinculadas, las que referencian la
  URL del Issue (`https://github.com/dueno/repo/issues/N` o la URL del
  servidor configurado) y las seleccionadas con `--task`, que es
  obligatorio para crear un Issue desde una tarea sin vínculo.
- `--full` ignora el cursor guardado y relee todos los Issues.
- Sin activar el adaptador no hay contacto: la ayuda y los errores de
  uso no abren ninguna conexión.

## Mapeo

Solo cuatro campos viajan en cada dirección:

| GitHub Issue | Tarea Boards |
| --- | --- |
| `title` | título |
| `body` (Markdown, verbatim) | descripción |
| `state` (`open`/`closed`) | estado: el primero de la lista configurada para `open`, el último (terminal) para `closed` |
| `labels[].name` | etiquetas |

Todo lo demás se conserva sin tocarlo: en el remoto no se envían los
campos no mapeados (hito, asignados, `state_reason`, campos
personalizados…), que quedan además registrados en el vínculo; en
local, importar y exportar solo escriben los cuatro campos mapeados,
así que la fecha de entrega, las dependencias o los comentarios de la
tarea sobreviven a un ciclo completo. Las entradas del endpoint que
sean pull requests se saltan. Los Issues no convierten en autoridad:
una tarea local es la que manda en su proyecto.

## Vínculo, cursor e idempotencia

El estado vive en `.interop/github.json` dentro del directorio del
backlog del proyecto y sobrevive a reinicios. Guarda, por
Issue (`dueno/repo#N`), la tarea vinculada, la huella de los campos
mapeados de cada lado en la última sincronización confirmada, la
marca `updated_at` observada y el resto no mapeado del Issue tal cual
vino. Guarda también un cursor de importación: el mayor
`updated_at` que consumió una tanda limpia completa. Releer desde el
cursor es seguro porque la planificación compara huellas: repetir la
misma importación o la misma exportación es un no-op, y borrar el
fichero de estado tampoco duplica, porque la tarea conserva la URL
del Issue en sus referencias y el vínculo se readmite por convergencia
cuando los cuatro campos mapeados coinciden. La adopción secundaria
por contenido solo ocurre al exportar, cuando una tarea seleccionada
con `--task` no tiene vínculo ni URL del Issue y el destino es crear
uno nuevo: al aplicar, el adaptador busca entre los Issues no
vinculados aquel cuyos cuatro campos mapeados (título, cuerpo,
etiquetas y estado) coinciden exactamente con los de la tarea, y solo
si hay exactamente un candidato así lo adopta, creando el vínculo sin
escribir en el remoto. Nunca adopta un Issue cuyo estado difiere del
de la tarea, aunque el título, el cuerpo y las etiquetas coincidan:
sin huella base no puede saberse qué lado se movió, así que ese caso
es un conflicto `INTEROP_CONFLICT` que retiene el candidato, deja el
Issue remoto intacto y no crea ningún vínculo ni Issue nuevo.
Tampoco adopta Issues ya vinculados a otra tarea, entradas que sean
pull requests ni coincidencias parciales; si hay más de un candidato
exacto, tampoco adopta ninguno y se crea un Issue nuevo. Un proyecto
sigue un único repositorio; apuntar a otro con estado ya guardado se
rechaza en vez de mezclar cursores.

## Conflictos y fallos

La planificación es de tres vías contra la huella base. Si solo se
movió el lado origen, el destino lo sigue al aplicar. Si solo se movió
el destino, esa dirección no lo sobrescribe (importar no pisa lo
editado en local; exportar no pisa lo editado en el remoto). Si ambos
lados se movieron a valores distintos, el registro queda **sin
aplicar**, el candidato se conserva en `pending` del estado y el
comando sale con `1` y el código `INTEROP_CONFLICT`; el resto de la
tanda sigue y el cursor no avanza. Un fallo de la API (estado de
error, red o TLS) sigue la misma regla por registro: nada aplicado a medias
en ese registro, candidato retenido y error tipado
(`INTEROP_API_ERROR`, `INTEROP_TLS_ERROR`), para poder reintentar la
misma operación. Resolver un conflicto es editar uno de los lados
para converger y volver a aplicar; nada se resuelve por reloj. El
lote no es atómico entre registros: cada registro aplicado guarda su
vínculo y su estado en el momento de aplicarlo, de modo que si un
registro posterior falla, los anteriores quedan aplicados y
enlazados, el cursor de importación no avanza y reintentar la misma
operación es idempotente (los registros ya aplicados vuelven como
`skip` o `converged`, sin duplicar). La atomicidad garantizada es por
registro, no de la tanda completa.

## Credencial y transporte

La credencial se lee solo del entorno, en este orden:
`HODEI_BOARDS_GITHUB_TOKEN`, el fichero nombrado por
`HODEI_BOARDS_GITHUB_TOKEN_FILE` (un fichero gestionado por un almacén
de secretos) o `GITHUB_TOKEN`. Nunca se escribe en el proyecto, en el
estado ni en la salida, y los extractos de error la redactan. Exportar
con `apply` exige credencial antes de la primera petición; las
lecturas y la importación pueden correr sin ella contra repositorios
públicos. La base de la API se configura con `--api-base-url` o
`HODEI_BOARDS_GITHUB_API_URL` (defecto `https://api.github.com`), y
HTTPS confía en el paquete PEM de `HODEI_BOARDS_GITHUB_CA` o en un
paquete de sistema. El mismo binario sirve para el servicio real y
para un servidor de pruebas local sin cambiar código; la suite
`interop_github` demuestra el ciclo completo contra un servidor local
que reproduce la API, incluido el rechazo `422` ante un título
ausente o en blanco y ante un estado distinto de `open`/`closed`, y el
servicio real de GitHub queda declarado `NOT_RUN` en la evidencia de
HDB-377.

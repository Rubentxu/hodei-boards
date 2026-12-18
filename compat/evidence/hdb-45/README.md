# Evidencia HDB-45 (A03): coordinación de claims y recuperación entre harnesses

Reproducir:

```sh
python3 compat/runner/hdb45_receipt.py
```

El runner ejecuta la suite nueva `cross_harness_claims` (recorridos
entre dos escritores incompatibles sobre el mismo almacén: procesos
CLI reales, dos instancias del almacén de ficheros y dos servicios
alojados sobre el mismo journal), las suites de regresión de HDB-29
(`claims`, `hosted_claims`, unidades del contrato y del proveedor de
fichero, contrato del store), el recorrido alojado sobre PostgreSQL
temporal (levantado y parado por el runner, residuos registrados) y
`cargo fmt --check`. Escribe `receipt.json` con el veredicto por AC.
Ningún caso se marca PASS sin haberlo ejecutado el propio runner; sin
cluster PostgreSQL local, ese tramo queda NOT_RUN.

## Qué demuestra cada recorrido

1. **AC1 simultáneo (local):** ocho procesos CLI reclaman la misma
   tarea a la vez; gana exactamente uno en generación 1 y el registro
   durable nombra solo al ganador.
2. **AC1 simultáneo (alojado):** dos instancias de
   `HostedClaimService` sobre el mismo journal reclaman un scope vacío
   tras una barrera; gana exactamente una. Antes del arreglo, ambas
   ganaban (generaciones 1 y 2 simultáneas): gap demostrado y corregido.
3. **AC1/AC3 (alojado):** una segunda instancia no puede robar una
   lease viva cuya expiración solo conoce la primera (el registro
   reconstruido desde el journal lleva expiración desconocida); el
   mismo principal sí adopta reanudando la generación del journal.
4. **AC1 cruzado por perfil:** un claim vivo del CLI (proveedor de
   fichero) bloquea el claim alojado sobre el mismo backlog; tras la
   liberación por el proceso CLI, el claim alojado procede.
5. **AC2 (local y alojado):** tras sucesión por expiración o por
   relevo legítimo, el token de la generación vieja no confirma ni
   renueva presentándolo en el harness obsoleto, ni siquiera después
   de que el sucesor renueve; en alojado tampoco prepara en el journal.
6. **AC3 timeout (local):** con el titular dentro del punto de
   confirmación reteniendo el mutex, el competidor agota el timeout
   del mutex sin liberar el scope ni consumir generación; al salir,
   contiende contra la lease viva.
7. **AC3/AC4 recuperación:** con una operación viva sin resolver, ni
   el reloj lejano ni el otro harness liberan el scope; el mismo actor
   en una instancia nueva adopta claim (misma generación) y operación
   (re-preparar por identidad devuelve el único registro; otro payload
   se rechaza), reconcilia el efecto una sola vez y confirma sin
   duplicar efectos.
8. **AC1 robo secuencial por clave obsoleta (alojado):** bob reclama
   la generación 1 vía la instancia B y libera allí; adopta la
   generación 1 vía la instancia A (A conserva su clave); alice
   sucede la generación 2 vía B con lease viva; el reclamo de bob
   vía A recibe `Contended` y el token de alice sigue confirmando.
   Antes del arreglo, bob obtenía la generación 3 robando la lease
   viva de alice.
9. **AC1 simultáneo entre procesos (alojado, P1-2):** dos procesos
   del sistema operativo reclaman el mismo scope alojado vacío
   sobre el mismo fichero SQLite compartido, liberados a la vez por
   una barrera de fichero, en 8 rondas con journals frescos; en cada
   ronda gana exactamente un proceso (generación 1) y el perdedor
   recibe `Contended` sin acuñar generación. Sin adquisición
   condicional, dos procesos que leyeran el scope vacío a la vez
   obtenían generaciones simultáneas.
10. **AC1/AC3 caída con expiración durable:** alice reclama y renueva
    vía una instancia; una instancia fresca (registro vacío, como
    tras una caída) contiende dentro de la expiración renovada —
    aunque haya pasado la original — y sucede en la generación 2
    cuando la expiración durable ya pasó; el token de la titular
    caída queda cercado. Antes, la expiración desconocida negaba
    la sucesión a otro principal para siempre (cuña permanente).

## Arreglo asociado (ronda 2: CAS durable en el store)

La ronda 1 (`hosted_claims.rs`) serializó la adquisición en el
proceso, negó la sucesión con expiración desconocida y reconcilió
cada lectura contra el journal; la revisión independiente encontró
dos vías residuales, cerradas en esta ronda:

- **P1-1 (secuencial):** la guarda de expiración desconocida se
  saltaba si el registro del reclamante contenía *cualquier* clave
  del scope, aunque fuera de una generación ya superada. Ahora el
  registro solo se usa cuando coincide con el journal en
  generación y titular; si el registro efectivo viene del journal
  con expiración 0 y titular distinto, se deniega siempre. Al
  coincidir, la expiración durable del journal manda sobre la del
  registro.
- **P1-2 (entre procesos):** el serial era por proceso y
  `acquire_writer` acuñaba la generación siguiente sin condición.
  Ahora el store persiste `lease_expires_at_unix` en la fila de
  lease del journal (SQLite y PostgreSQL, con migración de filas
  existentes a expiración desconocida) y `acquire_writer` exige el
  snapshot que el reclamante observó al decidir —titular,
  generación y expiración— comparado dentro de una sola
  transacción (SQLite: `BEGIN IMMEDIATE` con `busy_timeout`
  amplio, reintento breve de inicialización y reintento del CAS
  ante errores de bloqueo; PostgreSQL:
  bloqueo de fila `FOR UPDATE`). Quien pierde la carrera recibe
  `LeaseContended` y no acuña generación. La renovación persiste
  igualmente la nueva expiración con este CAS, así que ningún
  proceso sucede a un titular renovado en otro. El tramo
  PostgreSQL del recibo ejercita este mismo camino CAS sobre el
  journal temporal cuando hay cluster local; sin cluster queda
  `NOT_RUN` declarado, nunca PASS.

## Límites declarados (gaps con reconciliación propuesta)

- **Liberación entre procesos:** la tombstone de liberación sigue
  viviendo solo en el registro del proceso que libera (el journal
  no tiene transición de liberación). Otro proceso ve la lease
  hasta su expiración durable: la visibilidad cruzada de una
  liberación inmediata está acotada por esa expiración, no es
  instantánea. La sucesión del mismo principal sigue siendo
  siempre posible (adopta la generación del journal).
- **Leases heredadas con expiración desconocida (0):** las filas
  escritas antes de la columna durable conservan la guarda
  estricta: otro principal no sucede hasta que una instancia con
  registro coincidente (generación y titular) libere o reclame, o
  el titular reclame por una instancia fresca. Toda lease creada
  o renovada desde esta ronda persiste expiración real y sucede
  tras expirar desde cualquier proceso (recorrido 10).
- **Renovación simultánea del mismo principal entre procesos:**
  dos procesos del mismo titular que lean el mismo snapshot y
  renueven a la vez no obtienen ambos éxito: el CAS deja pasar a
  uno y el otro recibe `Contended` (falla cerrado; puede
  reintentar). Nunca hay dos generaciones vivas del mismo scope.
- **Exclusión explícita: composición mixta fichero+alojado
  simultánea sobre el mismo backlog.** Esta tarea declara fuera
  de alcance —no implementada— la ejecución simultánea del perfil
  de fichero y del perfil alojado sobre el mismo backlog: el
  proveedor de fichero nunca lee el journal alojado, así que un
  claim puramente local puede tomarse sobre un backlog con lease
  alojada viva si ambos perfiles comparten a la vez el mismo
  backlog, y ninguna composición viva ejecuta ambos perfiles a la
  vez sobre el mismo backlog. La dirección fichero→alojado sí
  está cubierta (recorrido 4: el claim alojado respeta el claim
  de fichero vivo adjunto). Reconciliación propuesta, fuera de
  esta tarea: componer la lectura cruzada en el proveedor local o
  declarar la exclusividad de perfil por backlog en la composición
  (OPS), como ya ocurre con la costura del journal no compuesto
  en mutaciones CLI locales (HDB-29).

## Sobre `treeDirtyAtGeneration`

El `receipt.json` de esta ronda registra
`head: 7867c0807c16ad29688d4ec181dd1f481da84c97` (el último commit
de código/tests previo a la evidencia) y
`treeDirtyAtGeneration: true`. Es el patrón normal
del commit de evidencia: el recibo se genera sobre ese `head` con
el código intacto, y tanto este `README.md` como el propio
`receipt.json` al escribirse quedan como modificaciones pendientes
que aterrizan en el commit hijo de evidencia; el runner calcula la
suciedad (`git status --porcelain`) antes de escribir el recibo,
así que todo recibo recién generado declara `true` en ese momento
—en esta ronda, por este `README.md` pendiente— hasta que su
commit lo absorbe. Lo auditable es que el `head` registrado es el
padre del commit de evidencia y que ningún fichero de código,
tests o runner estaba sin commitear respecto a ese `head`: lo
único pendiente al generar era la evidencia misma
(`compat/evidence/hdb-45/README.md` y, al completarse la escritura,
`compat/evidence/hdb-45/receipt.json`).

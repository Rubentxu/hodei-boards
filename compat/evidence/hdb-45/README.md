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

## Arreglo mínimo asociado (solo `hosted_claims.rs`)

Los recorridos alojados cruzados demostraron tres vías de doble
titularidad entre instancias del mismo proceso: (a) la expiración
reconstruida del journal se trataba como expirada y robaba la lease;
(b) un registro obsoleto en memoria autorizaba confirmar un token ya
superado; (c) dos instancias podían reclamar a la vez un scope vacío.
El arreglo serializa la adquisición en todo el proceso, niega la
sucesión a otro titular cuando la expiración es desconocida (sin
operaciones sin resolver; la cuarentena sigue mandando cuando las
hay) y reconcilia cada lectura contra la lease del journal, además de
verificar tras adquirir que la lease sigue siendo del reclamante.

## Límites declarados (gaps con reconciliación propuesta)

- **Sucesión alojada entre procesos:** dos procesos servidor con
  registros en memoria distintos no comparten el serial de proceso ni
  las expiraciones conocidas; la autoridad interproceso sigue siendo
  la generación del journal en `prepare/confirm`. Reconciliación
  propuesta: persistir la expiración de la lease en el journal
  (esquema del store, fuera del alcance de archivos de HDB-45) o un
  único proceso servidor alojado por journal.
- **Sucesión tras caída del titular (distinto principal):** si el
  titular desaparece sin liberar ni renovar y su expiración solo vivía
  en su registro, otro principal no puede sucederle desde una
  instancia nueva (falla cerrado a contención). Vías de recuperación:
  reclamación del mismo principal por una instancia fresca (adopta la
  generación) o liberación/expiración conocida en el proceso que
  reclama. Reconciliación propuesta: la misma persistencia de
  expiración en el journal anterior.
- **Dirección fichero→alojado ya cubierta; inversa no:** el proveedor
  de fichero no consulta el journal alojado, así que un claim
  puramente local puede tomarse sobre un backlog con lease alojada
  viva si ambos perfiles comparten a la vez el mismo backlog.
  Reconciliación propuesta: componer la lectura cruzada en el
  proveedor local o declarar la exclusividad de perfil por backlog en
  la composición (OPS), como ya ocurre con la costura del journal no
  compuesto en mutaciones CLI locales (HDB-29).

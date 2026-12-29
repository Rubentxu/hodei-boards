# Job de mantenimiento de volumen (HDB-299, KUBE-14)

Job de Kubernetes **separado del escritor** que respalda y restaura el
volumen privado del perfil privado (`/var/lib/hodei-boards`: árbol
`backlog/` con tareas, evidencia `.evidence/`, claims `.locks/` y el
estado operacional `.hodei-boards/operational-state/execution.db` con
el journal y el outbox de auditoría). El payload es
[`volume_job.py`](volume_job.py), solo biblioteca estándar de Python
(`tarfile`, `hashlib`, `sqlite3`), y el manifiesto es
[`volume-jobs.yaml`](volume-jobs.yaml), con tokens `__...__` que el
runner del ejercicio sustituye al renderizar (nombre del Job, imagen
por digest, claim, modo de montaje y SHA-256 esperado). El script
llega al pod por el ConfigMap `hdb299-volume-job-scripts`; el Job no
lleva ningún secreto.

## Procedimiento

1. **Parar el escritor.** `kubectl scale deployment --replicas=0` y
   verificar que no queda ningún pod de la app. Sin esta parada no
   hay respaldo: el Job monta el claim `ReadWriteOncePod` y solo
   puede correr con el escritor fuera.
2. **Respaldar.** El Job (claim montado en solo lectura) copia
   `backlog/` y `.hodei-boards/` a un staging en su `emptyDir`.
   Para `execution.db` copia primero el trío db/`-wal`/`-shm` en
   crudo al scratch escribible (con el escritor parado está
   quieto), lo abre en escritura para recuperar y checkpointar el
   WAL —una apertura en solo lectura de una BD WAL sobre un montaje
   de solo lectura no puede construir su índice `-shm`— y produce
   el fichero final con la API de respaldo de SQLite desde esa
   copia recuperada; el tar nunca contiene `-wal`/`-shm` sueltos.
   Excluye los directorios mutex transitorios de claims
   (`*.mutex`) y genera `MANIFEST.json` con el SHA-256 de cada
   fichero, igual que `packaging/backup.sh`. Después empaqueta
   `backup.tar.gz`, anuncia `BACKUP_READY sha256=...` y espera la
   marca de liberación.
3. **Sacar la copia del clúster.** El operador extrae el tar por
   `kubectl exec` (`cat` del scratch) al host, comprueba que su
   SHA-256 coincide con el anunciado y libera al Job, que termina
   con éxito.
4. **Cifrar en el host (fuera del camino del Job).** La imagen de
   mantenimiento `python:3.12-slim` no trae el módulo
   `cryptography` (comprobado en el ejercicio) y el `openssl enc`
   de la imagen no soporta cifrado autenticado AEAD, así que el
   cifrado **no se finge dentro del Job**: el host verifica el
   manifiesto del tar extraído y lo cifra con AES-256-GCM
   (`cryptography`, clave efímera del ejercicio generada en el
   host, nonce aleatorio de 12 bytes antepuesto y dato asociado
   `hdb299-backup-v1`). La clave nunca entra en el clúster ni en el
   repositorio; el recibo del ejercicio guarda solo la huella
   SHA-256 de la clave y de tar y cifrado.
5. **Restaurar a un PVC nuevo.** Se crea un claim distinto con la
   misma clase de almacenamiento. En el host se descifra la copia
   (la etiqueta GCM rechaza cualquier byte alterado antes de tocar
   el clúster), se verifica el SHA-256 del tar y el manifiesto, y
   solo entonces se pasa el tar al Job de restauración por el stdin
   de `kubectl exec`. El Job repite las guardas antes de instalar
   nada: SHA-256 del tar entrante contra el esperado, destino
   **vacío** (salvo `lost+found`), rutas del tar sin escape ni
   enlaces, manifiesto y `PRAGMA integrity_check` de SQLite. Solo
   si todo pasa instala `backlog/` y `.hodei-boards/` en el PVC,
   retira `-wal`/`-shm` y los mutex, como `packaging/restore.sh`.
6. **Reconciliar antes de aceptar escritura.** Con el PVC restaurado
   aún sin montar por la app, una pasada `inspect` del mismo script
   vuelca los hashes de las tablas del journal (`operations`,
   `audit_outbox`, `operational_receipts`) para compararlos con los
   del respaldo. Después se despliega el chart con
   `persistence.existingClaim=<claim restaurado>` y
   `bootstrap=false`, y por el túnel se comprueba, **antes de
   escribir**: la tarea (título, descripción, estado, criterios),
   su evidencia, el claim (titular y generación) y la segunda tarea
   de control. Solo con esa reconciliación en verde se acepta una
   escritura nueva.

## Rechazos (sin tocar el destino ni reabrir el servicio)

- **Copia corrupta:** un byte alterado en el cifrado lo detecta la
  etiqueta GCM en el host; un byte alterado en el tar lo detecta el
  SHA-256 esperado dentro del Job de restauración. En ambos casos
  no se instala nada y el PVC destino queda sin datos aceptados.
- **Destino ocupado:** cualquier entrada en el PVC destino (salvo
  `lost+found`) hace que el Job rechace con `destination-occupied`
  conservando intacto lo que ya hubiera.
- En ningún caso el chart se despliega sobre un destino no
  verificado: la verificación precede a
  `persistence.existingClaim`.

## Límites declarados

- **Cifrado dentro del Job: NOT_RUN.** La imagen base no trae
  `cryptography` y `openssl enc` no da AEAD; el ejercicio cifra en
  el host tras extraer el tar, como este documento describe. Un
  cifrado en el Job exigiría una imagen de mantenimiento propia con
  el módulo instalado y fijada por digest.
- El tar viaja en claro entre el pod del Job y el host por el canal
  de `kubectl exec` dentro del nodo kind local (loopback del host
  de ejercicio); fuera de este ensayo efímero haría falta cifrar en
  el origen o un canal con TLS.
- La garantía de escritor único la da el modo `ReadWriteOncePod`
  ejercitado en HDB-297 (binder del scheduler con el provisioner
  local-path de kind); un driver CSI real sigue **NOT_RUN**.

El ensayo completo y reproducible vive en
[`compat/evidence/hdb-299/`](../../compat/evidence/hdb-299/).

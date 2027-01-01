# Política N−1: volver a la versión anterior

«N−1» es la versión inmediatamente anterior a la activa. Esta
política dice qué se conserva de N−1 en cada superficie y cómo se
vuelve a ella sin perder datos. Se aplica a los tres perfiles de
[la página por perfil](perfiles.md).

Regla general: **volver nunca reescribe datos de proyecto**. Las
tres superficies de vuelta son, respectivamente, un cambio de
enlace (`current`), un movimiento de puntero de canal y un rollback
de Helm. Ninguna copia ni migra el corpus Markdown.

## Perfil local (prefijo versionado)

**Qué se conserva de N−1.** Cada instalación deja intacta la
versión anterior completa en `<prefijo>/versions/<etiqueta>/`:
binario, bundle, completados, utilidades, `build-receipt.json` y
`package-manifest.json`. Instalar una versión nueva no borra la
anterior. Los proyectos del usuario nunca viven dentro del prefijo:
viven en su propia raíz (`backlog/` + `.hodei-boards/`), fuera del
alcance del instalador.

Las versiones instaladas por el carril de distribución
verificable (HDB-421) usan exactamente el mismo prefijo versionado;
`rollback.sh` y `uninstall.sh` viajan en el destino de prueba y en
`<prefijo>/versions/<etiqueta>/share/hodei-boards/utilities/`.

**Cómo se vuelve.**

```sh
ls "<prefijo>/versions"                                   # localiza la etiqueta N−1
sh rollback.sh "<prefijo>" 0.1.0-<rev-anterior>
"<prefijo>/bin/hodei-boards" --version                    # verifica la vuelta
```

`rollback.sh` comprueba que el `--version` de la etiqueta coincide
con su revisión y repunta `current` atómicamente (symlink nuevo +
`rename`). No instala ni copia nada. Si la versión anterior nunca
se instaló en este prefijo, no hay N−1 local que recuperar:
instala su paquete con `install.sh` (que conserva la versión
actual y pasa a apuntar a la nueva) y después decide con
`rollback.sh`.

**Desinstalar sin perder proyectos.**

```sh
sh uninstall.sh "<prefijo>"
```

Retira solo `versions/`, `current` y `bin/hodei-boards`, y lista lo
conservado si el prefijo tenía ficheros ajenos. Los proyectos fuera
del prefijo no se miran ni se tocan.

**Respaldo antes de actualizar.** El corpus local es Markdown
legible por versiones compatibles, pero ninguna versión garantiza
leer formatos futuros que ella misma no escribió. Antes de
actualizar un proyecto que te importa, respáldalo:

```sh
sh packaging/backup.sh <raíz-del-proyecto> <destino.tar.gz>
```

La restauración (`packaging/restore.sh`) verifica SHA-256 por
fichero e integridad SQLite antes de instalar nada en un destino
vacío. Volver de binario no sustituye a este respaldo si la versión
nueva ya escribió datos con un formato que N−1 no entiende: en ese
caso restaura el respaldo tomado antes del cambio.

## Canales de promoción `rc`/`stable` (registro del operador)

Los canales controlados de HDB-300 son punteros sobre el registro
de staging local, no descargas públicas: `rc` apunta a la candidata
ensayada y `stable` a la promovida, cada movimiento firmado y
encadenado en el historial del propio manifiesto de canal
(`scripts/promote_channel.py`, `scripts/verify_channel.py`). El
destino de prueba de distribución de HDB-421 también es solo de
prueba (`published=false`, `announcesAvailability=false`): el canal
público sigue pendiente y no autorizado, y ninguna prueba de staging
anuncia disponibilidad pública.

**Qué se conserva de N−1.** El puntero anterior no se destruye: el
documento de canal es append-only y cada secuencia enlaza con la
anterior por digest. Una promoción guarda el valor previo de
`stable` en el historial.

**Cómo se vuelve.** Con el mecanismo de revocación del propio
carril, que restaura el puntero `stable` al valor anterior registrado
y documenta el motivo:

```sh
python3 scripts/promote_channel.py revoke \
  --staging-url "$STAGING_URL" --token-file <token-operador> \
  --channel-pub <pub> --channel-pin <pin> --cosign-key <clave> \
  --approval-file <aprobación.json> \
  --release-notes-file <notas.txt> --reason "<motivo>"
python3 scripts/verify_channel.py --channel stable \
  --staging-url "$STAGING_URL" --token-file <token-solo-lectura> \
  --channel-pub <pub> --channel-pin <pin> \
  --staging-pub <pub> --staging-pin <pin> --out-dir <salida>
```

Promover no recompila nada (el digest de `rc` pasa tal cual a
`stable`) y revocar tampoco: solo se mueve el puntero verificado.
Esto es un procedimiento del operador con acceso al registro; un
usuario final de los perfiles de esta documentación no necesita
tocarlo, y el paquete de soporte
(`hodei-boards doctor --support`) lo declara como «not queried»
en vez de fingir una comprobación que no hizo.

## Kubernetes (perfiles privado y de equipo)

**Qué se conserva de N−1.** La revisión anterior del release de
Helm (con su digest de imagen) y, sobre todo, el volumen de datos:
el chart anota el PVC con `helm.sh/resource-policy: keep`, así que
`helm uninstall` no lo borra. Los datos del proyecto viven en el
volumen, no en la imagen ni en el release.

**Cómo se vuelve.**

```sh
helm history hodei-boards -n hodei-boards
helm rollback hodei-boards <revisión-anterior> -n hodei-boards
kubectl -n hodei-boards port-forward svc/hodei-boards 6420:6420
curl -fsS http://127.0.0.1:6420/readyz
```

El rollback redespliega la revisión anterior con su imagen por
digest; el volumen se monta tal cual. Si la revisión anterior no
sabe leer el estado que dejó la nueva (mismo criterio que en
local), restaura en un destino vacío el respaldo de
`packaging/backup.sh` y reinstala apuntando con
`persistence.existingClaim` y `bootstrap=false`. La instalación en
un clúster real está declarada `NOT_RUN` en la evidencia local
(`python3 deploy/helm/validate_chart.py` valida lint, render y
esquema); el procedimiento anterior es el documentado y el que
ejercita esa validación, no una instalación real presenciada.

## Qué no promete esta política

- No hay downgrade automático de formatos de datos: la vuelta es
  de binario/puntero/release, y los datos se protegen con respaldo.
- No hay rollback entre perfiles: pasar de equipo a local exige
  respaldar el proyecto y restaurarlo en el otro perfil.
- Los canales externos de publicación (Release y npm) están
  pendientes; cuando existan, su N−1 seguirá siendo el puntero o
  la versión inmediatamente anterior del mismo canal, y esta
  política se actualizará con el mecanismo real.
- Verificar siempre tras volver: `hodei-boards --version` (local)
  o `/readyz` más `/api/capabilities` (Kubernetes), y
  `hodei-boards doctor --support` si algo no cuadra.

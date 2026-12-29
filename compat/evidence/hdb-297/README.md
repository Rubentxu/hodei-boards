# HDB-297 — Ensayar instalación y aislamiento en Kubernetes (KUBE-13)

## Qué se entrega

Ensayo en vivo y reproducible sobre un clúster **efímero** kind
`hdb297` (provider Podman), destruido al terminar junto con el
registro local. El runner
[`run_kube_exercise.py`](run_kube_exercise.py) ejecuta la secuencia
completa y escribe [`receipt.json`](receipt.json) con los 22 checks,
los comandos exactos y los negativos. No se ha añadido carril
PipelineK a propósito: el ensayo crea y destruye infraestructura
(clúster kind + registro), así que es un ejercicio bajo demanda como
los runners de HDB-296, no una puerta de CI local.

## Comando reproducible (sin secretos)

```sh
CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$PWD/target" \
  python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)" \
  --receipt target/hdb279-receipt.json
python3 compat/evidence/hdb-297/run_kube_exercise.py \
  --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
  --build-receipt target/hdb279-receipt.json
```

El runner exige `MemAvailable >= 20 GiB` antes de crear el clúster,
construye la imagen OCI (Dockerfile HDB-285, `--pull=never`) desde
el binario build-once, la publica **por digest** en un `registry:2`
local real y despliega el chart privado (HDB-280) tirando de ese
digest —nada de tags `:latest` ni builds ad-hoc sin digest—.

## Plataforma realmente usada

| Pieza | Valor ejercitado |
| --- | --- |
| kind / nodo | kind v0.33.0, nodo `kindest/node` v1.37.0, containerd 2.3.4, un solo nodo control-plane |
| Provider | Podman (`KIND_EXPERIMENTAL_PROVIDER=podman`); el `docker` del host también apunta a Podman |
| CNI | **kindnetd** (el de por defecto de kind, `disableDefaultCNI: false`), imagen `kindest/kindnetd:v20260820-69b56db7` |
| Volumen | Provisioner local-path que kind trae de serie (StorageClass `standard`, `rancher.io/local-path`, imagen `kindest/local-path-provisioner:v20260820-69b56db7`) |
| Registro | `registry:2` en la red `kind` de Podman con alias `registry` + publicación solo-loopback en el host; el nodo tira por digest vía mirror containerd `http://registry:5000` ([`kind-config.yaml`](kind-config.yaml)). Sin auth: el control de acceso ya se ejercitó en HDB-296; aquí el recurso es el pull real por digest desde el registro |
| Admisión | PodSecurity `enforce=restricted` en los namespaces de la app y del atacante |
| Herramientas | kubectl cliente v1.38.0, helm v4.3.3, podman 6.2.1; manifiesto de imagen publicado `sha256:f3d02120…03d34` (el del recibo) |

## Resultados (recibo `receipt.json`: 22/22 PASS)

AC1:
- `cni_pod_to_pod`: conectividad real pod a pod por DNS de servicio
  y por IP directa del pod bajo kindnetd.
- `app_install_ready`: chart privado en namespace `restricted`,
  rollout Ready, sondas `/readyz` (startup+readiness) y `/healthz`
  (liveness) en el `Deployment`, PVC `Bound` con
  `accessModes=[ReadWriteOncePod]` (volumen `pvc-…`, clase
  `standard`) e imagen `registry:5000/hodei-boards/image@sha256:…`.
- `task_via_tunnel_create`: por port-forward al servicio,
  `GET /healthz=200`, `GET /api/capabilities=200`,
  `POST /api/tasks=201` (`TASK-1`) y relectura `GET
  /api/tasks/TASK-1=200` con el título.
- `restart_persistence` + `task_via_tunnel_after-restart`: tras
  `kubectl rollout restart` (pod nuevo), la tarea se relee vía
  túnel desde el mismo volumen.
- `upgrade_persistence` + `task_via_tunnel_after-upgrade`: tras
  `helm upgrade` (revisión 2) con `bootstrap=false` y
  `resources.limits.memory=768Mi`, rollout Ready y la tarea sigue
  ahí; el chart conserva el PVC (`resource-policy: keep`) y sirve
  el proyecto existente sin re-bootstrap.

AC2:
- `networkpolicy_enforced` (control del mecanismo): en un par
  pod-a-pod de sondeo, un deny-all apaga la conexión (timeout en
  connect, fallo DNS en egress) y al retirarlo vuelve a conectar.
  kindnetd **sí** aplica NetworkPolicy en esta versión de kind.
- `podsecurity_restricted_rejects`: un pod root/privilegiado/sin
  seccomp en namespace `restricted` es rechazado con
  `violates PodSecurity "restricted:latest"`. El pod conforme (el
  propio chart y el pod atacante `restricted`) arranca.
- `other_pod_cannot_connect`: el pod de otro namespace conecta a
  un servicio de control (prueba positiva de que su red funciona)
  pero agota el timeout contra
  `boards-hodei-boards.hodei-boards.svc.cluster.local:6420`: lo
  para el ingress deny-all de la NetworkPolicy del chart.
- `app_egress_blocked`: `busybox wget -T 5 http://example.com/`
  dentro del pod de la app falla (`wget: bad address
  'example.com'`, DNS egress denegado por `egress: []`); el pod
  atacante sin esa policy sí conecta a `example.com:80`.
- `second_mount_denied`: un segundo pod intentando montar el
  mismo PVC de la app queda `Pending` con
  `FailedScheduling: … PersistentVolumeClaim with
  ReadWriteOncePod access mode already in-use by another pod`.

### Compatibilidad de port-forward por CNI

Con el CNI de kind (kindnetd) el port-forward funcionó en las tres
fases (install, restart, upgrade): el túnel va de kubectl al
kubelet vía apiserver y no pasa por la política de red del pod, así
que el deny-all del chart no lo afecta (y la puerta `Host` de la
API local admite `localhost`/`127.0.0.1`). Cilium y otros CNI:
**NOT_RUN** (ver abajo). Dos tropiezos de invocación quedaron
corregidos en el runner: las flags de `kubectl port-forward` deben
ir antes del recurso posicional, y la forma `ip:local:remote` hizo
leer la IP como puerto con nombre del servicio en kubectl 1.38; la
forma ejercitada y válida es `local:remote` conectando a
`localhost`.

## Mecanismo RWOP, dicho con honestidad

kind no trae driver CSI: su provisioner es el local-path con estilo
in-tree (`rancher.io/local-path`, sin objeto `CSIDriver`). El PVC
con `ReadWriteOncePod` se provisiona de verdad y el PV declara
`[ReadWriteOncePod]`; la denegación del segundo montaje simultáneo
la ejecuta el **kube-scheduler** (volume binder: «already in-use by
another pod») y la cesión al nuevo pod al liberar el anterior se
comprobó en la exploración. La garantía single-writer en el lado
del driver CSI (`NodePublishVolume`) es **NOT_RUN** por ausencia
de CSI en este stack; ningún PVC fingido en su lugar.

## Limpieza (verificada en el recibo y fuera de él)

El runner destruye en `finally`: `kind delete cluster --name
hdb297`, `podman rm -f hdb297-registry`, borra los tags locales de
la imagen del ensayo y cierra los túneles. Comprobación
independiente tras la pasada final: `kind get clusters` sin
`hdb297`, sin contenedor `hdb297-registry` y sin tags `hdb297` en
podman. La red `kind` de Podman es infraestructura compartida del
provider (anterior a este ensayo, la usan otros clústeres kind):
queda en pie a propósito, con **0 contenedores adjuntos**. Nada de
esta infraestructura queda viva.

## NOT_RUN y límites

- **CSI RWOP en el driver (NodePublish single-writer): NOT_RUN** —
  no hay CSI en el stack; la denegación ejercitada es la del
  scheduler/binder (arriba).
- **Port-forward bajo Cilium u otro CNI: NOT_RUN** — solo kindnetd,
  el CNI por defecto de kind, ejercitado de principio a fin.
- **Perfil de equipo (HDB-293, serve-team/TLS): NOT_RUN** — se
  ejercita el perfil privado, suficiente según la ficha.
- **Clúster multi-nodo: NOT_RUN** (un solo nodo control-plane).
- **Registro externo o con red fuera de loopback: NOT_RUN** —
  `registry:2` solo en la red kind + loopback del host, sin auth
  (la variante con Bearer y alcances es la de HDB-296).
- **kind con provider docker: NOT_RUN** — se usó el provider Podman.

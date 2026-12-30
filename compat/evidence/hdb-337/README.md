# HDB-337 — Endurecimiento de la puerta de promoción privada

Ensayo en vivo y reproducible sobre un clúster **efímero** kind
`hdb337` (provider Podman), destruido al terminar junto con el
registro local. El runner
[`run_hardening_exercise.py`](run_hardening_exercise.py) instala el
perfil privado desde el chart OCI, ejecuta la puerta endurecida en
**modo normal** (sin `--lab-mode`; el digest de chart observado lo
deriva el gate del registro con `--chart-manifest-url`), repite en
vivo los tres negativos admitidos como huecos en HDB-305 y sondea
la aplicación real de la NetworkPolicy con tráfico. Escribe
[`receipt.json`](receipt.json) con los checks (`rc`, veredicto y
códigos por negativo), los comandos exactos, los digests de imagen
y chart y el resultado de la sonda. La puerta, el recolector y la
guía viven en [`deploy/promotion/`](../../deploy/promotion/README.md).

## Comando reproducible (sin secretos)

```sh
python3 deploy/promotion/test_check_promotion.py   # 82 casos offline
python3 compat/evidence/hdb-337/run_hardening_exercise.py
```

El runner exige `MemAvailable >= 20 GiB` antes de crear el clúster
(en esta pasada: 61 193 076 kB) y **no compila Rust**: reutiliza la
imagen local `localhost/hodei-boards:hdb36-full-21373a90e747`
(binario de una revisión anterior, declarado en el recibo en
`image.sourceImage`) porque otro worker estaba compilando en la
máquina y el ejercicio cubre chart+gate, no un binario nuevo. La
imagen reutilizada arranca el perfil privado (init + `browser`) y
el rollout fue `successfully rolled out`. El digest que promueve
es el de la imagen **publicada en el registro de laboratorio**
(tabla siguiente), derivado de la cabecera
`Docker-Content-Digest` del tag recién publicado — no de
`RepoDigests[0]`, que en fuentes multi-arch puede apuntar al digest
del índice original, inexistente en el registro nuevo (causa de un
`ImagePullBackOff` en una pasada intermedia, corregido en el
runner).

## Plataforma realmente usada

| Pieza | Valor ejercitado |
| --- | --- |
| kind / nodo | kind v0.33.0, un nodo control-plane, provider Podman |
| CNI | kindnetd el de por defecto de kind; registro `registry:2` hermano en la red del nodo (alias `registry`, mirror `registry:5000`) |
| Volumen | Provisioner local-path (`standard`, no CSI); claim `ReadWriteOncePod` 1Gi del chart |
| Registro | `registry:2` en loopback/red kind; chart OCI con `helm push/pull --plain-http`; el gate deriva el digest del chart por HEAD/GET al manifiesto |
| Namespace | `hdb337-priv` (nuevo), PodSecurity `enforce=restricted` |
| Herramientas | kubectl cliente v1.38.0, helm v4.3.3, podman 6.2.1 (ver `host.versions` en el recibo) |

## Artefactos publicados por digest

| Artefacto | Valor |
| --- | --- |
| Imagen de app (`registry:5000/hodei-boards/image`, fuente `localhost/hodei-boards:hdb36-full-21373a90e747`) | `sha256:0f7ad2428a81d1138e31308dd11f220d26e9d632bd56264bbf5c2d211ac73c8f` |
| Chart OCI `hodei-boards` versión `0.2.0-rc.1` | `sha256:e4d28a09a617cc806e5e8c49378835a37e16d32be710edf7fcb98df17b0a2bff` (push y cabecera del registro coinciden) |
| Imagen de sonda (`python:3.12-slim` reutilizada) | `sha256:65372a275caf83b5ec18958dff902c46ee84f8a3199210f158dd160e7d14ba23` (digest del tag en el registro del laboratorio, derivado por cabecera) |

## Secuencia ejercitada

1. **Instalación desde OCI** en namespace nuevo (`hdb337-priv`),
   `bootstrap=true`, rollout `successfully rolled out`.
2. **Positivo en modo normal** (`gate_positive_normal_mode`
   PASS): gate con `--expected-image-repository`,
   `--expected-image-digest`, `--expected-chart-digest` y
   `--chart-manifest-url` → `rc=0`, `verdict=PROMOTE`,
   `labMode=false`, `chartDigestSource=registry`, sin fallos.
   Los dos `NOT_RUN` restantes son los honestos de kind:
   enforcement sin evidencia de sonda en esta invocación y
   `csi-driver-not-run` (local-path no es CSI). **No hizo falta
   `--lab-mode` ni cambiar el render esperado.**
3. **Negativo NodePort vivo** (`gate_denies_live_nodeport` PASS):
   `kubectl patch svc boards-hodei-boards {"spec":{"type":"NodePort"}}`
   → snapshot fresco → gate `DENY` `service-nodeport-exposed`.
   Restaurado a `ClusterIP`.
4. **Negativo binding de grupo vivo**
   (`gate_denies_group_binding` PASS): `ClusterRoleBinding`
   `hdb337-neg-group` Group `system:masters` → `cluster-admin`
   → gate `DENY` `broad-credentials-group-binding`. Borrado.
5. **Negativo 2 réplicas vivas** (`gate_denies_two_live_replicas`
   PASS): `kubectl scale deployment --replicas=2` (render sigue
   en 1; **no hubo que tocar el render esperado**) → gate `DENY`
   `deployment-live-replicas-mismatch`. Restaurado a 1.
6. **Sonda de enforcement con tráfico real** (AC4, ver abajo) y
   gate con `--networkpolicy-enforcement-evidence`.
7. **Limpieza total**: `kind delete cluster hdb337`, registro
   borrado, tags locales `127.0.0.1:<puerto>/…:hdb337` retirados;
   sin clústeres ni contenedores `hdb337` al terminar (checks
   `cleanup_cluster`/`cleanup_registry` PASS).

## AC4 — Enforcement de red por tráfico real

El PASS por nombre de DaemonSet/CNI se eliminó del gate
(`cni-name-alone-never-passes-enforcement` offline; en vivo el
positivo sin evidencia deja `networkpolicy-enforcement-not-evidenced`
en `NOT_RUN`). Tras el dictamen goldfish, la evidencia exige
**esquema ligado completo** (namespace = el del gate, contexto,
target IP/pod, puerto, source fuera del selector, intentos,
timeout por intento y timestamps): un `{"result": "denied"}`
pelado deniega como malformada, y un resultado `allowed` es FAIL
en cualquier modo. El runner genera ese documento desde la sonda
ejecutada (ver `enforcementProbe.evidence` en el recibo); sigue
siendo una **atestación del operador** no verificable
criptográficamente por el gate (límite declarado).

La sonda crea un pod **objetivo** con las etiquetas de la app
(seleccionado por la NetworkPolicy `deny-all` del chart) escuchando
en 6420 y un pod **sonda** fuera del selector que intenta conectar
30 veces (timeout 3 s por intento). Resultado observado en esta
pasada: **los 30 intentos expiraron** (`probe=denied`), es decir el
tráfico que la política debe denegar no llegó al listener en este
clúster kind v0.33.0. El runner generó la evidencia con el
**esquema ligado completo** desde esa sonda (ver
`enforcementProbe.evidence` en el recibo: namespace, contexto,
target, puerto, source fuera del selector, 30 intentos, timeout
y timestamps) y con ella el gate pasó `networkpolicy-enforcement`
y promocionó (`gate_enforcement_after_probe` PASS; único `NOT_RUN`
restante: `csi-driver-not-run`). Comportamiento actual del gate:
un `{"result": "denied"}` pelado deniega como
`networkpolicy-enforcement-evidence-malformed`, y un resultado
`allowed` es **FAIL siempre** (también sin `--strict`), no
`NOT_RUN` promocionable. Salvedad viva declarada: un esquema
completo **inventado** (p. ej. `attempts: 1`, contexto y timestamps
fabricados) también supera la validación — el fichero es una
atestación del operador sin mínimo de intentos ni frescura
exigidos; es un límite de confianza declarado, no una prueba
criptográfica, y no debe venderse como tal.

Precisión: el objetivo es un listener sintético que lleva las
mismas etiquetas y por tanto la misma política y el mismo camino
CNI que el pod de la app; no es tráfico contra el pod de la app en
sí. Si la sonda hubiese sido permitida, el gate habría denegado
con `networkpolicy-enforcement-allowed` en cualquier modo: en
esta pasada no fue el caso.

## Otros hallazgos de las pasadas intermedias (ya corregidos)

- **Bindings bootstrap de plataforma**: un clúster kind/kubeadm
  recién creado trae bindings privilegiados propios
  (`cluster-admin` → Group `system:masters`,
  `kubeadm:cluster-admins`, `system:kube-controller-manager` → su
  User, …). Tras el dictamen goldfish (el nombre solo era un
  bypass: tres sondas con nombres de plataforma obtenían PROMOTE),
  el gate solo exime **tuplas exactas** — `ClusterRoleBinding` +
  nombre + `roleRef` + subjects completos sin extras — en bindings
  vivos. Las tres sondas bypass ahora deniegan en offline
  (`bootstrap-name-extra-subject-denies`,
  `bootstrap-name-rolebinding-denies`,
  `bootstrap-name-wrong-roleuser-denies`) y la tupla legítima
  sigue exenta. Ver huecos declarados en la guía.
- **Digest multi-arch**: ver «Comando reproducible» (cabecera del
  tag publicado, nunca `RepoDigests[0]`).
- **Red del registry**: el registro debe unirse a la red que el
  contenedor nodo usa de verdad (patrón HDB-304); una red `kind`
  obsoleta deja el alias `registry` inalcanzable y todo pull en
  `ImagePullBackOff`.

# Evidencia HDB-302 (KUBE-30): primera instalación y soporte

## Qué se entrega

- **Página por perfil** ([`docs/perfiles.md`](../../../docs/perfiles.md)):
  local privado, Kubernetes privado y equipo, cada uno con qué
  instala, comando de instalación real copiable, primera tarea en
  menos de cinco minutos y vuelta/desinstalación. Sin enlaces a
  canales pendientes (Release/npm externos no existen todavía: se
  mencionan como pendientes en texto).
- **Ejemplo reproducible de cinco minutos** ejercitado de verdad:
  guía ([`docs/ejemplo-cinco-minutos.md`](../../../docs/ejemplo-cinco-minutos.md))
  y script ([`docs/ejemplo-cinco-minutos.sh`](../../../docs/ejemplo-cinco-minutos.sh))
  que instala el paquete HDB-283 en un prefijo limpio, crea el
  proyecto, crea la primera tarea por CLI, genera la configuración
  MCP stdio de HDB-290 y prueba el handshake contra el binario
  instalado. Este runner lo cronometra por paso en entorno limpio
  (prefijo y HOME temporales vacíos, PATH mínimo), sin telemetría.
- **Política N−1** ([`docs/politica-n-1.md`](../../../docs/politica-n-1.md)):
  qué se conserva de la versión anterior en el prefijo local
  (`rollback.sh`), en los canales `rc`/`stable` (revocación de
  HDB-300) y en Kubernetes (`helm rollback` + PVC retenido).
- **`SECURITY.md`** en la raíz: sin buzón privado publicado (el
  reporte privado de GitHub no está activado; endpoint 404
  comprobado el 2026-12-29, `has_issues: true`), procedimiento
  preparado sin inventar direcciones, divulgación coordinada y qué
  diagnóstico adjuntar.
- **Canal de incidencias**: las del repositorio (admiten issues
  públicos) con plantilla
  [`.github/ISSUE_TEMPLATE/incidencia.md`](../../../.github/ISSUE_TEMPLATE/incidencia.md).
- **Diagnóstico redactado (AC2):** `hodei-boards doctor --support`
  imprime versión, plataforma/glibc, rutas del proyecto/config,
  conteos, salud del corpus (solo conteos) y salud de canales
  locales, sin títulos, cuerpos, nombres de fichero del corpus ni
  secretos. Su stderr en fallos de resolución también sale
  redactado (mismo redactor, `$HOME` colapsado a `~`). El `doctor`
  clásico no es un paquete redactado: es salida local de revisión
  (IDs, rutas y motivos a propósito); solo sus líneas de referencia
  y sus errores de diagnóstico/reparación pasan por el redactor de
  credenciales. La declaración completa está en
  [`docs/perfiles.md`](../../../docs/perfiles.md).

## Comando reproducible (sin secretos)

```sh
python3 compat/evidence/hdb-302/run_thirdparty_exercise.py --package <paquete.tar.gz-de-HDB-283>
# Sin --package, el runner construye el paquete (build-once + make_package) en un temporal; exige árbol limpio.
sh docs/ejemplo-cinco-minutos.sh <paquete.tar.gz>
CARGO_BUILD_JOBS=2 cargo test -p hodei-boards -j2 --offline --test doctor_support --test doctor_repairs --test completions --test cli
```

## Resultados (recibo `receipt.json`)

15/15 checks PASS. AC1 PASS, AC2 PASS. Paquete de la corrida:
`0.1.0-3867bc259206`, 43 ficheros, glibc requerida 2.39 (host 2.44).

| Paso del tercero | Tiempo |
| --- | --- |
| 1. Instalar paquete en prefijo limpio | 0,660 s |
| 2. Comprobar versión instalada | 0,003 s |
| 3. Crear el primer proyecto (`init --no-git`) | 0,003 s |
| 4. Crear la primera tarea por CLI | 0,009 s |
| 5. Configuración MCP + handshake stdio real | 0,014 s |
| 6. Verificar (`task list` + `doctor --support`) | 0,010 s |
| **Total del tercero (paquete en mano)** | **0,699 s** |

Estos tiempos finos son del runner Python (`perf_counter`). El
script publicado se cronometra a sí mismo en segundos enteros:
ver la sección siguiente.

El setup (build-once + empaquetado, ~7 min en el host del ejercicio
con `-j2`) no cuenta en los cinco minutos: pertenece a quien
publica el artefacto. El handshake MCP negoció
`protocolVersion 2025-06-18` (serverInfo `backlog.md 1.57.4`) con
48 herramientas, lanzando el servidor desde la entrada exacta que
genera `mcp config`.

| Check | AC | Resultado |
| --- | --- | --- |
| install_clean_prefix, installed_version_line, init_first_project, create_first_task, mcp_config_and_handshake, verify_task_and_support_bundle | AC1 | PASS (entorno limpio, tiempos en el recibo) |
| rollback_mechanical_repoint | AC1 | PASS (repuntado mecánico entre etiquetas; doble build real en HDB-283) |
| uninstall_preserves_project | AC1 | PASS (proyecto fuera del prefijo intacto) |
| support_bundle_has_no_task_content | AC2 | PASS (título ausente del paquete) |
| support_redacts_planted_secrets | AC2 | PASS (Bearer, `token=`, `password:`, userinfo URL, PEM, título y nombre de fichero plantados: ninguno aparece) |
| doctor_preview_redacts_bearer | AC2 | PASS (token enmascarado, texto ordinario conservado) |
| doctor_preview_redacts_new_forms | AC2 | PASS (`token =`, JSON con espacios, `api-key=`, `password:` de varias palabras y segunda URL: ningún marcador aparece) |
| published_example_script_ejemplo_pass | AC1 | PASS (`.sh` publicado reejecutado tal cual en entorno limpio; ver sección siguiente) |
| no_pending_channel_links | AC2 | PASS (sin URLs externas ni destinos Release/npm en la documentación nueva; pendientes solo como texto) |

## Script publicado reejecutado tal cual

El runner reejecutó `docs/ejemplo-cinco-minutos.sh` tal cual está
publicado, con el mismo paquete prebuilt y un `HOME`/trabajo
limpios propios (`publishedExampleScript` en `receipt.json` guarda
el comando, el código de salida y stdout/stderr completos). Su
salida, recortada a los pasos y al cierre:

```text
paso 1 (instalar paquete en prefijo limpio): 1s
paso 2 (comprobar versión instalada): 0s
paso 3 (crear el primer proyecto): 0s
paso 4 (crear la primera tarea): 0s
MCP OK: protocolVersion=2025-06-18 serverInfo={'name': 'backlog.md', 'version': '1.57.4'} tools=48
paso 5 (conectar agente MCP stdio (config + handshake)): 0s
paso 6 (verificar (task list + doctor --support)): 0s
total tercero: 1s
EJEMPLO-PASS work=/tmp/muse-811dc235fc1b/hdb302-89kpcr0l/ejemplo-published
```

Es decir: el `.sh` ejecuta los mismos pasos que la guía y los que
cronometra fino el runner, pero con tiempos gruesos en segundos
enteros propios; la identidad afirmada antes («exactamente estos
pasos cronometrados») queda corregida en la guía y sustituida por
esta reejecución registrada.

Suite Rust durable asociada (`doctor_support`, 10 tests PASS):
paquete sin fugas sobre proyecto con secretos plantados, sin
proyecto (exit 1 sin filtrar), preview del doctor clásico redactado,
rechazo de `--support` combinado con `--fix`, y un caso por cada
gap de redacción corregido (`token =` con espacios, JSON con
espacios, claves con guion/espacio, `password:` de varias palabras,
URLs múltiples en una línea) más el stderr de `--support` sin
proyecto redactado con `$HOME` colapsado. Suites previas tocadas:
`doctor_repairs` 13 PASS, `completions` 7 PASS, `cli` 11 PASS y
`packaging/test_release_package.py` 11 PASS.

## Puntos de abandono observados (y ajuste aplicado)

- **PATH tras instalar:** `command not found` si no se exporta
  `prefix/bin`; la guía lo exporta y verifica con `--version`.
- **Binario suelto:** sin paquete no hay manifiesto que verificar;
  la guía parte del paquete (HDB-283 retiró el modo binario).
- **`init` en vacío:** exige nombre y, sin `--no-git`, repo Git;
  el ejemplo usa nombre entrecomillado + `--no-git`.
- **Build-once con destino compartido sucio:**
  `lock-cache-mismatch` en el host; destino dedicado al construir.
- **URL de MCP esperada:** el transporte es stdio; la guía lo
  declara y el ejemplo prueba el handshake.
- **Configuración MCP canonizada:** `mcp config` apunta a
  `versions/<etiqueta>/bin/hodei-boards` aunque se invoque vía
  `prefix/bin` (mismo binario resuelto); se lanza la entrada
  generada tal cual y se documenta regenerar tras un rollback.
- **Adjuntar salidas sin redactar:** el doctor clásico imprime
  líneas de referencia del corpus; ahora redacta credenciales y la
  plantilla exige `doctor --support`.

Sin telemetría por defecto: ningún paso envía datos fuera de la
máquina; los tiempos son locales del ejercicio.

## NOT_RUN y límites honestos

- Clientes MCP reales de terceros (Claude, Cursor, VS Code):
  **NOT_RUN** (igual que HDB-290); el handshake usa un cliente
  JSON-RPC sintético propio contra el binario instalado.
- Instalación en clúster real para los perfiles Kubernetes:
  **NOT_RUN** en esta tarea; la validación local es
  `python3 deploy/helm/validate_chart.py` (ver `deploy/oci/README.md`).
- Rollback entre dos builds distintos: probado en HDB-283; aquí se
  ejercita el repuntado mecánico de `rollback.sh` entre etiquetas.
- Descarga pública (GitHub Releases y npm): pendiente; por eso no
  hay enlaces ni botones hacia esos canales en la documentación.
- Windows y macOS: sin host; el paquete local es Linux x86_64.
- Selección explícita fallida (`--workspace-project`/`--workspace-file`)
  junto a `doctor --support`: el error sale redactado y sin bundle
  (la selección explícita manda sobre el bundle); caso no ejercitado
  por separado. Con `BACKLOG_CWD` inválido o candidatos ambiguos sí
  hay bundle con `project: unavailable` y stderr redactado.

## Reversión

```sh
git revert --no-edit <commit-evidencia> <commit-docs> <commit-doctor>
```

Retira `doctor --support` y la redacción añadida, la página por
perfil, el ejemplo, la política N−1, `SECURITY.md`, la plantilla de
incidencias y esta evidencia. Los paquetes de soporte ya emitidos
son texto inerte; las configuraciones MCP generadas quedan huérfanas
pero funcionales (siguen apuntando a `mcp start`), y borrarlas es
cambiar un fichero JSON sin tocar datos.

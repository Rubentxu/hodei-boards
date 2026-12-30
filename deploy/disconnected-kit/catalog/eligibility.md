# Elegibilidad para catálogos públicos: Artifact Hub y MCP Registry (HDB-306)

Evaluación de los requisitos reales de cada registro, qué se
cumple hoy y qué no, y la decisión: **no registrar nada en esta
entrega**. La línea roja de HDB-306 (AC2) es absoluta: ningún
paquete se registra sin control del namespace, y ningún MCP
remoto se anuncia sin además la certificación del servicio de
equipo **KUBE-29, ya entregada en HDB-305** (evidencia en
`compat/evidence/hdb-305/`: 105 checks, 103 PASS + 2 NOT_RUN
declarados; el MCP remoto Streamable HTTP ejercitado contra el
pod A/B). La certificación existe; el control de namespace no
está probado en este entorno, así que el anuncio sigue sin
hacerse. Nada de credenciales ni altas reales en esta tarea.

Fuentes contrastadas (documentación oficial, consultadas para
esta evaluación): Artifact Hub — guía de repositorios y de
chart Helm OCI (`artifacthub.io/docs/topics/repositories/` y
`.../repositories/helm-charts/`); MCP Registry — quickstart y
autenticación (`modelcontextprotocol/registry`, docs:
quickstart de publicación y authentication). El MCP Registry
se declara en *preview* por su propia documentación (puede
haber cambios incompatibles antes de disponibilidad general):
otra razón para no fijar un anuncio prematuro.

## Artifact Hub

Requisitos reales para listar el chart OCI
`oci://<registro>/charts/hodei-boards`:

| Requisito | Estado |
| --- | --- |
| Cuenta de Artifact Hub y alta del repositorio en el panel de control (con organización propia si se quiere namespace de organización) | **No cumplido**: sin cuenta ni credenciales en este entorno, y están prohibidas en el repo |
| Control del namespace/repositorio OCI de destino donde vive el chart (Artifact Hub indexa el registro que el editor declara; el nombre del repositorio es único en el índice) | **No cumplido**: no hay registro público del operador; solo laboratorios loopback (HDB-296/300/304–306) |
| Anotaciones `artifacthub.io/*` en `Chart.yaml` (licencia, enlaces, cambios, mantenedores…) | **Cumplido en lo publicable sin inventar**: `artifacthub.io/license: MIT` y `artifacthub.io/links` (Source/Support) están en el chart desde HDB-306; mantenedor con correo **ausente a propósito**: ningún correo de mantenedor está publicado en este repo |
| Fichero de propiedad `artifacthub-repo.yml` con el `repositoryID` emitido por Artifact Hub tras el alta, subido al registro con la etiqueta especial `artifacthub.io` (Verified Publisher / ownership claim) | **Plantilla lista** (`artifacthub-repo.yml` en este directorio); el ID solo existe tras el alta — **NOT_RUN** |
| Versiones del chart como tags semver válidos en el registro OCI | Cumplible: el chart va con versión exacta (`0.2.0-rc.1` en esta entrega; una publicación estable exigiría versión final) |

Procedimiento cuando el operador lo ejecute (documentación
oficial de Artifact Hub, repositorios Helm OCI): iniciar sesión,
añadir el repositorio `oci://<registro>/charts/hodei-boards`,
copiar el `repositoryID` emitido al fichero, y subirlo:

```sh
oras push \
  <registro>/charts/hodei-boards:artifacthub.io \
  --config /dev/null:application/vnd.cncf.artifacthub.config.v1+yaml \
  artifacthub-repo.yml:application/vnd.cncf.artifacthub.repository-metadata.layer.v1.yaml
```

**Decisión Artifact Hub: NO registrar (NOT_RUN).** Faltan la
cuenta y el control del namespace público; las anotaciones y la
plantilla de propiedad quedan versionadas y listas.

## MCP Registry oficial

Requisitos reales para anunciar el MCP remoto de `serve-team`
(entrada *remote-only*, sin paquetes, según el quickstart
oficial):

| Requisito | Estado |
| --- | --- |
| Certificación del servidor remoto (la puerta KUBE-29 de este ecosistema) | **Cumplido**: HDB-305 certificó el MCP remoto Streamable HTTP (`initialize` negociado, `tools/list`, lectura; `task_claim` anunciado no ejecutable y `create_task` no soportado, declarados). Citar esa evidencia, no re-certificar |
| Control del namespace del nombre: `io.github.<usuario u organización>/*` exige `mcp-publisher login github` con una cuenta/organización GitHub controlada (organización: rol Owner); el namespace reverse-DNS (`com.example/*`) exige TXT DNS en el ápice del dominio o fichero en `/.well-known/mcp-registry-auth`. El registro verifica el control del **namespace**, no el de la URL remota | **No cumplido**: ninguna credencial GitHub/DNS utilizable ni prueba de control en este entorno; `<github-owner>` queda como placeholder en la plantilla. Sin esa prueba, publicar sería anunciar un namespace ajeno: prohibido por AC2 |
| URL remota pública y accesible (`remotes[].url`, streamable-http) | **No cumplido**: no hay despliegue público de `serve-team`; la URL es placeholder `<operator-public-host>` |
| `server.json` válido y publicación con `mcp-publisher publish` tras el login | Plantilla lista (`mcp-server.template.json`: nombre-placeholder, título, descripción, repositorio GitHub del producto, versión `0.1.0`, `remotes` streamable-http sin `packages`). `mcp-publisher` no está en este host — **NOT_RUN** |
| Registro en *preview* (aviso oficial): cambios incompatibles y resets de datos posibles antes de GA | Riesgo declarado: decidir el momento con conocimiento |

Procedimiento cuando el operador lo ejecute: decidir
namespace (GitHub `io.github.<owner>` es la vía natural: el
repositorio del producto vive bajo esa cuenta), sustituir los
dos placeholders, desplegar `serve-team` tras TLS en la URL
pública, y:

```sh
mcp-publisher login github   # o el método DNS/HTTP si el namespace es reverse-DNS
mcp-publisher publish server.json
```

**Decisión MCP Registry: NO registrar ni anunciar (NOT_RUN).**
La certificación KUBE-29 (HDB-305) ya no es el obstáculo; lo
son el control de namespace probado y la URL pública, ambos
fuera del alcance y de las credenciales de esta tarea.

## Qué sí queda entregado y verificado

- Metadatos de catálogo del kit (`catalog-metadata.json`,
  generado por `build_kit.py`): enlaza perfil (local/privado/
  equipo), soporte (documento y alcance) y versión verificable
  (digest de cada artefacto y versión exacta del chart,
  contrastados contra el manifiesto firmado por
  `verify_kit.py`).
- Anotaciones Artifact Hub en el chart y plantillas de
  registro de ambos catálogos (este directorio).
- Procedimientos de registro documentados arriba, para que el
  alta sea un acto del operador con sus credenciales, no un
  artefacto de esta entrega.

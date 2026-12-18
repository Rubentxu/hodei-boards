# HDB-48 (Agent Skills A06) — Proyección de hallazgos externos en el expediente

El adaptador de lectura `external_findings` proyecta referencias a hallazgos producidos fuera de Boards (CogniCode Guard, AgentChanges y revisiones independientes) dentro del plano observado del expediente de una tarea. Boards guarda solo la referencia: productor, identidad del hallazgo en el productor, ancla (fichero, línea, símbolo y hash de contenido) y estado declarado por el productor (`vigencia`). Nunca copia cuerpos, mensajes, títulos ni severidades ajenas, nunca lee el almacén privado de ningún productor y nunca crea un segundo tracker: la autoridad del hallazgo sigue siendo su productor y Boards solo lo referencia.

## Criterios de aceptación

- **AC1 — Un hallazgo no crea tarea ni bloquea automáticamente.** Cada referencia proyectada lleva `createsTask: false` y `blocksClosure: false` por construcción; los hallazgos no alimentan brechas, intervenciones ni cumplimiento, y un `Done` nativo con hallazgos abiertos sigue visible como `Done`. La prueba negativa compara los ficheros de tarea antes y después de leer el expediente con hallazgos: ninguno creado ni modificado.
- **AC2 — La revisión mantiene productor, ancla y vigencia.** Productor, ancla y estado se conservan literales (*verbatim*) desde el documento del productor; Boards no los re-deriva. La identidad de la proyección es un resumen determinista de productor + hallazgo + ancla, así que reconstruir sobre el mismo documento reproduce la misma referencia sin duplicados.
- **AC3 — Navegación desde el expediente a la evidencia autorizada.** Cuando la referencia nombra un registro de evidencia de Boards presente en el mismo expediente, la proyección declara `resolution: internal` y `resolvesTo` con ese registro: el destino vive en el plano de evidencia ya autorizado de la misma vista y la consulta semántica existente lo nombra con sus referencias `evidence-record`. Si la referencia apunta fuera, se muestra tal cual con `resolution: external` y su contenido privado nunca se resuelve ni se copia.

## Formatos de entrada (documentos aportados por el llamante)

El expediente nunca escanea ni importa almacenes: el llamante pasa uno o más documentos con `--findings <fichero>` (repetible) al leer el expediente por CLI. Se detecta la forma por las claves del documento:

1. **CogniCode Guard** — informe de `cognicode-guard scan --format json`: envoltura con `observations[]` (`rule_id`, `file_path`, `line`, `kind`, `source`, `provenance`, y `fingerprint` cuando el productor lo emite), tal como publica el propio `next-actions` de la versión instalada. Solo sobreviven productor (`cognicode-guard`), identidad (`fingerprint` o resumen opaco de coordenadas cuando falta), ancla (fichero/línea/hash) y estado `observed`. El `rule_id`, el `kind`, la procedencia y cualquier mensaje se descartan al analizar.
2. **AgentChanges** — lista de notas del contrato documentado (`review_brief` / `notes_list`): `id`, `file`, `line`, hash de ancla de contenido, `kind` y `status`. Solo sobreviven identidad, ancla y `status` literal; el `kind` (incluido `blocker`), el título, el cuerpo y los checks se descartan, para que ninguna severidad ajena pueda convertirse en puerta de Boards.
3. **Documento genérico de referencia** (revisiones independientes y referencias manuales), definido desde los contratos existentes de evidencia:

```json
{
  "findings": [
    {
      "producer": "independent-review",
      "findingId": "rev-1",
      "status": "open",
      "observedAtUnix": 1900000000,
      "evidenceRecordId": "sup-1",
      "anchor": { "file": "src/lib.rs", "line": 9, "symbol": "run_local", "hash": "…" }
    }
  ]
}
```

`evidenceRecordId` es el único camino que resuelve dentro del almacén (AC3); sin él, toda referencia queda externa.

## Superficies

La proyección vive en el modelo puro del expediente (`hodei-boards-core::dossier`), así que aparece donde aparece la vista compartida, sin duplicar formatos:

| Superficie | Aparición |
| --- | --- |
| CLI `hodei-boards dossier --findings <fichero>` | Sí: único punto de entrada de documentos; sin la opción, la dimensión se declara `unknown` en cobertura |
| API local `GET /api/work/tasks/{id}/dossier` | Misma forma de vista; sin documento aportado declara `unknown` (paridad CLI == API verificada sin hallazgos) |
| MCP | Sin herramienta de expediente en esta base (verificado en el catálogo de herramientas); la navegación reutiliza `task_semantic_explain` y la lista de evidencia existentes |

Esta decisión mantiene la paridad `dossier == CLI == API` de HDB-42: una sola vista, un solo constructor, y los hallazgos jamás derivan cumplimiento en ninguna superficie.

## Tramo vivo frente a *fixtures*

- **Guard (vivo, envolturas real, observaciones NOT_RUN).** `cognicode-guard 0.27.5` está instalado: el *runner* ejecuta un escaneo real sobre un fixture propio con el *rulepack* de humo derivado del ejemplo oficial `agent-target` y alimenta la envoltura real al CLI. En este entorno el escaneo completa (`complete`) pero el *rulepack* de ejemplo no produce observaciones (aplicabilidad vacía), así que el caso de observaciones vivas es **NOT_RUN** con esa causa registrada; el analizador se demuestra contra un fixture sintético con la forma publicada por `next-actions`, etiquetado como sintético. No se inventa ninguna observación.
- **AgentChanges (NOT_RUN).** El binario `agc` no está en el `PATH` (`command -v agc` vacío), aunque existe almacén local del usuario, privado por diseño y nunca leído. El analizador se demuestra contra un fixture sintético construido desde las referencias documentadas de la *skill* `agentchanges-review`.
- **Revisiones independientes.** Sin productor único: se demuestran con el documento genérico de referencia de esta entrega.

## Límites y reconciliación propuesta

- El ancla de Guard sin `fingerprint` recibe una identidad opaca por resumen de coordenadas; si el productor publica identidad estable, adoptarla sin cambiar el modelo solo exige preferir ese campo (ya se prefiere cuando existe).
- La API local no acepta documentos de hallazgos por petición en esta base; si hiciera falta, la reconciliación es añadir el mismo llamante de fichero tras el *gate* de autorización, sin tocar el núcleo.
- Los hallazgos no llevan `vigencia` derivada por Boards: si el ancla dejó de existir, el estado sigue siendo el declarado por el productor hasta que este lo re-observe. Es deliberado (autoridad en el productor).

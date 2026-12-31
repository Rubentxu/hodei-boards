# HDB-353 — La pantalla real de Agentes en ambos marcos

El destino Agentes resolvía su contenido por la preferencia de marco:
con `hodei.studioNavigation=false` (la misma URL
`/projects/hod/agents`) el componente servía la vista provisional
declarada `StudioDeclaredView` (R9-18) en lugar de la pantalla real
entregada por HDB-324/HDB-327. Con la opción predeterminada aparecía
el catálogo completo (52 entradas servidas).

## Corrección (parche web `0166`)

Contenido por capacidad, marco por preferencia:

- `StudioAgents` ya no lee la preferencia: sirve siempre la pantalla
  real (`StudioAgentsFrame`). El marco Studio/clásico lo sigue
  eligiendo la preferencia `hodei.studioNavigation` en el shell
  (`BrowserFrame`/`SideNavigation`), que es donde pertenece.
- La página resuelve el contenido desde el catálogo servido
  (`GET /api/capabilities/discover`, conteos declarados y
  disponibles por perfil/superficie) y desde los permisos efectivos
  del contexto (`canWrite` del acceso del navegador más el documento
  discover): sin servidor local (snapshot) o con catálogo vacío
  servido, muestra la denegación explícita `studio-agents-denied` en
  ambos marcos, sin ofrecer capacidad alguna como activa. Los
  veredictos por operación (disponible/denegado/ausente con motivo y
  alternativa) se conservan tal cual desde HDB-327.
- La vista provisional desaparece junto con su último uso: era el
  único llamador de `StudioDeclaredView`; se elimina el componente,
  el import muerto en `App.tsx`, y el destino `agents` pasa a ruta
  real (`projectPath: '/agents'`) en `studio-frame.ts`.
- El botón «Ir al agente» del flujo de dependencias anunciaba que la
  vista «llega con R9-18» sin navegar; ahora navega a la ruta real
  (`../agents`) y la prop se renombra `onGoToAgent`.

Bundle reconstruido con `scripts/rebuild_web_bundle.py` (nunca el
minificado a mano): manifiesto de 166 parches con `all_match=true`,
`NOTICE.md` y el conteo de `capability_traversal` alineados en el
mismo commit.

## Evidencia (esta carpeta)

Semilla controlada del kit R9 (workspace HOD/PK/ND, arnés
`hdb308_seed` + alineaciones de `hdb344_receipt`) servida por el
binario construido; proyecto temporal fuera del repo.

- `agents-studio-1280.png`, `agents-studio-390.png`: marco Studio.
- `agents-classic-1280.png`, `agents-classic-390.png`: marco clásico
  (`hodei.studioNavigation=false`), misma pantalla real.
- `agents-snapshot-{studio,classic}-1280.png`: sitio exportado sin
  servidor (`canWrite=false`): denegación explícita en ambos marcos.
- `probe-results.json`: resultados de la sonda (catálogo de 52
  filas servidas y conteo «52 capacidades» en ambos modos y anchos;
  castellano desde almacenamiento vacío y con semilla; denegación de
  `task.create` en perfil de solo lectura con motivo HTTP 403 y
  alternativa en ambos modos; foco devuelto a
  `studio-agents-detail` al cerrar el detalle abierto desde Agentes
  en modo clásico; cambio de proyecto Studio
  `/projects/hod/agents` → `/projects/pk/agents` conservando la
  sección; en clásico el enlace de proyecto de la sidebar lleva a
  `/projects/pk/board` por su semántica habitual y la ruta
  `/projects/pk/agents` sirve la pantalla real por enlace directo).
- `receipt.json`: SHA del candidato, del bundle y del binario, y la
  medición por propietario.

## Medición por propietario (R9-17/R9-18, HDB-324)

Método del propietario: porcentaje de píxeles con diferencia máxima
RGB > 32, con la región de escritorio sin los primeros 234 px;
aquí descompuesta además en lateral (234 px) y lienzo completo. La
referencia es la del kit R9 en `prev/` del ZIP R10 (sin repintar
ninguna): `agents-1280.png` y `agents-390.png` son del marco Studio,
así que el veredicto contra oráculo aplica al modo Studio. La base
(`evidencia/pixeles.csv` del ZIP R10) ya era DIFERENCIA en `agents`
para HDB-324 en ambos anchos.

| Captura | Región | Completa | Lateral | Veredicto |
| --- | --- | --- | --- | --- |
| studio 1280 vs kit | 2,2330 % | 1,8398 % | 0,0825 % | DIFERENCIA preexistente (base 2,1325 / 1,7577 / 0,0825); sin DIFERENCIA nueva |
| studio 390 vs kit | 1,8128 % | 1,8128 % | — (sin lateral en la base móvil) | DIFERENCIA preexistente (base 1,6056); sin DIFERENCIA nueva |
| classic 1280 vs kit | 11,2654 % | 27,1490 % | 98,1499 % | Sin oráculo de kit para el marco clásico: es la diferencia de marco por diseño |
| classic 390 vs kit | 18,2252 % | 18,2252 % | — | Ídem (cabecera clásica frente a topbar Studio) |

El lateral Studio reproduce exactamente la base (0,0825 %), lo que
confirma método y estado; el contenido clásico es el mismo por
testids y datos servidos (coordinación, catálogo de 52, consola),
desplazado por la geometría propia del marco clásico.

## Pruebas

- `cargo test -j2 -p hodei-boards --test capability_traversal`:
  9 passed (incluye el manifiesto de 166 parches).
- `bun test src/test/web-studio-frame.test.tsx` (fuentes del parche):
  4 pass, con el contrato actualizado (sin vista declarada, ruta
  real de Agentes, denegación declarada en el código).
- Reconstrucción: `scripts/rebuild_web_bundle.py` verifica
  `all_match=true` con 166 parches sobre el estado commiteado.

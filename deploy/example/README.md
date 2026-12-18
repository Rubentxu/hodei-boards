# Ejemplo de despliegue alojado (HST-01)

Ejemplo mínimo del contrato de despliegue de Hodei Boards para la frontera de
identidad y registro de HST-01. No sustituye al binario de producto ni afirma
paridad con Backlog.md; el servidor HTTP completo, MCP y la CLI remota con sus
protocolos completos pertenecen a PAR-13/PAR-12, y el chart/OCI a OPS-01.

## Contratos publicados observados

Las versiones de `hodei-boards.example.toml` son las versiones publicadas
observadas en el `Cargo.lock` del workspace y fijadas en los manifiestos:

| Contrato | Versión observada | Uso |
| --- | --- | --- |
| `hodei-hrn` | `0.2.1` | Identidad HRN de WorkItem, Project, BacklogSource, Repository y BoardView |
| `hodei-authz` | `0.1.2` | `PrincipalAuthenticator`, `verify_principal`, `VerifiedContext` y evaluación Cedar |
| `hodei-authz-axum` | `0.2.1` | Middleware Axum fail-closed `authorize_with_state` |

No se importan `hodei-iam`, el kernel ni `hodei-graph-client` de Artifacts.

## Identidad

El proveedor Hodei se integra por el puerto publicado
`PrincipalAuthenticator` y su verificación `verify_principal`. El registro
solo conserva referencias IAM como HRN; no crea un directorio de credenciales,
roles o claims globales.

## Política de ejemplo

`policy.cedar` contiene permisos concretos para las acciones implementadas y
evaluadas por Boards (`ReadWorkItem`, `ReadProject`, `ReadSource`,
`ReadDocument`, `ReadDecision`) sobre tipos de recurso reales del esquema
declarado `boards-authz-1` (HST-03). No inventa roles, grupos ni claims.
Editar el fichero es un borrador: solo decide al publicarse como un bundle
efectivo con revisión nueva. Las pruebas de
integración de `crates/hodei-boards/tests/interfaces.rs` cargan este mismo
fichero para ejercitar la ruta HTTP alojada.

## Almacenamiento propio

El registro usa almacenamiento propio de Boards (`owner = "hodei-boards"`) y
no reutiliza el storage de otro producto. El adaptador actual es en memoria
detrás del puerto `RegistryStore`; el estado operacional durable (PostgreSQL
alojado / SQLite local) se incorpora en HST-02 y OPS-01.

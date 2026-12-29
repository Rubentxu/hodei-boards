# Seguridad y reporte de vulnerabilidades

Hodei Boards trata el contenido de las tareas como información del
usuario: el diagnóstico pensado para incidencias
(`hodei-boards doctor --support`) está redactado por construcción y
nunca incluye títulos, cuerpos, nombres de fichero del corpus ni
valores de secretos. Esta página declara cómo reportar una
vulnerabilidad sin publicar el detalle explotable.

## Canal privado: estado honesto

Comprobado el 2026-12-29 contra el repositorio remoto
(`github.com/Rubentxu/hodei-boards`, público):

- El repositorio **admite incidencias públicas** (`has_issues: true`
  en la API de GitHub).
- El mecanismo de **reporte privado de vulnerabilidades de GitHub
  no está activado**: el endpoint de la API para esa capacidad
  responde 404 y no existe ningún buzón (dirección de correo u
  otro formulario) publicado en el repositorio.

Por tanto, a fecha de esta página **no hay un buzón privado
operativo que declarar**. No se publica ninguna dirección porque no
existe: inventarla daría una falsa sensación de canal seguro.

## Procedimiento mientras tanto

1. **No abras una incidencia pública con el detalle explotable**
   (pasos de reproducción, payloads, secretos de ejemplo, ni
   contenido real de tareas).
2. Abre una incidencia pública **sin detalle** que diga solo que
   quieres reportar una vulnerabilidad en privado y en qué
   componente la has observado (p. ej. «superficie MCP stdio»,
   «instalador», «servidor de equipo»). El mantenedor responde en
   esa misma incidencia para acordar un canal privado (activar el
   reporte privado de GitHub o el que se convenga) antes de que
   compartas el detalle.
3. Comparte el detalle solo por el canal privado acordado:
   descripción, impacto, versiones afectadas y reproducción mínima
   sin secretos reales.

Este es el procedimiento preparado mientras el reporte privado no
esté activado. Si en el futuro se activa, esta página se
actualizará con el mecanismo real y el procedimiento anterior
quedará retirado.

## Política de divulgación coordinada

- El mantenedor procurará acusar recibo en un plazo orientativo de
  7 días y acordar un plan de corrección y publicación con quien
  reporta.
- La divulgación pública se coordina con la corrección: se publica
  el aviso y la versión corregida a la vez que el detalle, salvo
  acuerdo contrario. Como orientación, si no hay respuesta tras el
  contacto inicial se buscará una ventana de unos 90 días antes de
  divulgar por cuenta propia.
- Se dará crédito a quien reporta salvo petición expresa de
  anonimato. No hay programa de recompensas.
- Reportar de buena fe, sin acceder a datos ajenos ni degradar el
  servicio, se considera conducta bienvenida; esta página no es
  una autorización para pruebas contra sistemas de terceros.

## Qué adjuntar (sin secretos)

- Salida de `hodei-boards doctor --support` (versión,
  plataforma/glibc, rutas, conteos y salud de canales, redactada).
- `hodei-boards --version` y, si aplica, la etiqueta de la versión
  instalada (`ls <prefijo>/versions` en el perfil local).
- Pasos de reproducción mínimos con datos inventados.
- Impacto observado y componentes sospechosos.

**Nunca adjuntes:** tokens, contraseñas, claves privadas, ficheros
de credenciales, cabeceras `Authorization` reales, ni contenido de
tareas reales (títulos, cuerpos o nombres de fichero). Si un dato
de esos es imprescindible para reproducir, sustitúyelo por un valor
inventado con la misma forma.

## Alcance

Aplica al código y la documentación de este repositorio (CLI, MCP
stdio, servidor local y de equipo, instaladores y charts). Las
dependencias externas publicadas (por ejemplo `hodei-hrn` o
`hodei-authz` en crates.io) se reportan además a sus propios
responsables cuando la vulnerabilidad sea suya.

# Licencias del sistema operativo de la imagen OCI (HDB-285)

Registro de referencias y procedencia, sin reproducir textos de
licencia en el repo: los textos aplicables a cada paquete del sistema
operativo viajan **dentro de la imagen**, en
`/usr/share/doc/<paquete>/copyright` (ficheros que Debian instala con
cada paquete y que `dpkg` conserva en la imagen final). El inventario
exacto de paquetes presentes en una imagen construida se genera en el
`Dockerfile` en tiempo de construcción y queda en
`/usr/local/share/hodei-boards/legal/os-packages.tsv` (nombre, versión
y arquitectura de cada paquete instalado, sin textos inventados).

## Base fijada

| Elemento | Valor |
| --- | --- |
| Imagen base | `docker.io/library/debian:trixie-slim` |
| Digest (manifiesto) | `sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0` |
| Sistema | Debian GNU/Linux 13 (trixie), `DEBIAN_VERSION_FULL=13.8` según el `/etc/os-release` de la imagen base presente en local al fijar el digest |
| glibc de la base | 2.41 (`ldd --version` en la base local); el binario build-once exige `GLIBC >= 2.39` (véase `compat/evidence/hdb-279/`) |

El digest es el `RepoDigest` de la imagen `debian:trixie-slim`
presente en el almacén local al ejecutar HDB-285; `podman image
exists …@sha256:…` lo confirmó sin descarga. Con Docker el mismo
digest fija la base: si no está en local, el motor la obtiene por
digest o el build falla, nunca por una etiqueta móvil.

## Paquetes añadidos (fijados por versión exacta)

| Paquete | Versión fijada en el `Dockerfile` | Uso |
| --- | --- | --- |
| `busybox-static` | `1:1.37.0-6+b9` | Sonda de salud de la imagen (`busybox wget` contra `/healthz`) |
| `ca-certificates` | `20250419+deb13u1` | Almacén de CA del sistema para cualquier uso TLS |

Ambas versiones son los candidatos de `apt-cache policy` en la base
local el día de la fijación. Si una versión fijada sale del pool de
Debian, el build falla (`apt-get install` no la encuentra) en lugar
de derivar en silencio: la actualización es deliberada (revisar
digest, versiones y esta tabla en la misma ocasión).

## Referencias de licencia (procedencia)

- Condiciones de distribución de Debian y del sistema base:
  <https://www.debian.org/license> (todo el sistema se distribuye
  bajo la DFSG; cada paquete conserva su licencia concreta).
- Software libre de Debian: <https://www.debian.org/social_contract>.
- Por paquete: `/usr/share/doc/<paquete>/copyright` dentro de la
  imagen; ese fichero es el texto que acompaña a la versión exacta
  instalada y es la referencia que cubre su redistribución.
- BusyBox: <https://busybox.net/license.html> (GPLv2); el texto
  aplicable a la versión instalada viaja en
  `/usr/share/doc/busybox-static/copyright`.
- `ca-certificates`: paquete de datos de Debian cuyo contenido son
  certificados raíz de terceros con sus propias condiciones; cada
  certificado conserva su aviso en `/usr/share/doc/ca-certificates/`
  y en `/usr/share/ca-certificates/` dentro de la imagen.

## Producto

Las licencias propias del producto no son del sistema operativo y se
registran en su propio carril (HDB-278, `scripts/license_control.py`).
Dentro de la imagen quedan en `/usr/local/share/hodei-boards/legal/`:
`LICENSE` (MIT, raíz del repo), `NOTICE-web.md` y `Geist-OFL.txt`
(activos web) y el `os-packages.tsv` generado arriba.

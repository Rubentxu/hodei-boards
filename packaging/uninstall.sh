#!/bin/sh
# Desinstala Hodei Boards de un prefijo conservando los proyectos.
#
# Uso: packaging/uninstall.sh <prefijo>
#
# Solo retira lo que el instalador posee dentro del prefijo:
#   versions/            (directorios de versiones instaladas)
#   current              (enlace a la version activa)
#   bin/hodei-boards     (enlace a traves de current)
# Todo lo demas del prefijo queda intacto y se lista como conservado.
# Los proyectos del usuario (backlog/ + .hodei-boards/ de cada
# proyecto) nunca viven bajo el prefijo de instalacion: viven en sus
# propias raices, fuera de este, y la desinstalacion no los toca ni
# los mira. Si el prefijo queda vacio, se retira tambien.
set -eu

if [ "$#" -ne 1 ]; then
    echo "usage: $0 <prefix>" >&2
    exit 2
fi
PREFIX=$1
case $PREFIX in
    /*) ;;
    *) PREFIX=$(pwd)/$PREFIX ;;
esac
case $PREFIX in
    /|/bin|/usr|/usr/bin|/etc|/var)
        echo "error: prefijo peligroso, se niega la desinstalacion: $PREFIX" >&2
        exit 1
        ;;
esac
if [ ! -d "$PREFIX" ]; then
    echo "error: el prefijo no existe: $PREFIX" >&2
    exit 1
fi

rm -rf "$PREFIX/versions"
rm -f "$PREFIX/current"
rm -f "$PREFIX/bin/hodei-boards"
rmdir "$PREFIX/bin" 2>/dev/null || true

PRESERVED=$(find "$PREFIX" -mindepth 1 -maxdepth 1 -printf '%f\n' 2>/dev/null | sort || true)
if [ -z "$(find "$PREFIX" -mindepth 1 -print -quit 2>/dev/null)" ]; then
    rmdir "$PREFIX"
    echo "HDB283-PASS uninstall prefix=$PREFIX removed=yes preserved=(none)"
else
    echo "HDB283-PASS uninstall prefix=$PREFIX removed=yes preserved=$(echo "$PRESERVED" | tr '\n' ' ')"
    echo "nota: lo conservado en el prefijo no lo gestiona el instalador; los proyectos del usuario, fuera del prefijo, no se han tocado"
fi

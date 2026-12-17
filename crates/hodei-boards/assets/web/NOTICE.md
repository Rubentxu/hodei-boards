# Frontend heredado: procedencia y avisos

Los ficheros de este directorio (`index.html`, `chunk-x36h4g4n.js`,
`chunk-t03whq8k.css`, `favicon-nj6r3f8v.png`) son el bundle compilado del
cliente React original de Backlog.md fijado en `compat/oracle.lock`
(commit `236629be15381f6c3694026854d6e53441b2280c`, paquete 1.57.4,
fuente `src/web/` del snapshot). El binario Rust los embebe con
`include_bytes!` (véase `src/interfaces/web_assets.rs`) y los sirve sin
descargas en tiempo de ejecución: el CSS lleva las fuentes Geist como
`data:` URI y el JS solo llama a la API local relativa (`/api/*`, `/ws`).

Este frontend es **transitorio**: es la interfaz heredada tal cual, sin
reescribir en Rust/WASM. Declararlo así forma parte del corte PAR-14
(HDB-20); la navegación workspace multiproyecto es PAR-17 y los recorridos
de mantenimiento son PAR-21.

## Licencia del frontend (MIT)

Copyright (c) 2025 Backlog.md

Permission is hereby granted, free of charge, to any person obtaining a
copy of this software and associated documentation files (the
"Software"), to deal in the Software without restriction, including
without limitation the rights to use, copy, modify, merge, publish,
distribute, sublicense, and/or sell copies of the Software, and to
permit persons to whom the Software is furnished to do so, subject to
the following conditions:

The above copyright notice and this permission notice shall be included
in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

## Fuentes Geist (SIL Open Font License 1.1)

Las fuentes Geist Variable y Geist Mono Variable empaquetadas en el CSS
(`src/web/fonts/` del snapshot) son Copyright 2026 The Geist Project
Authors (https://github.com/vercel/geist-font) y se distribuyen bajo la
SIL Open Font License, Version 1.1: uso, copia y redistribución libre
incluidos en este producto, sin vender la fuente por sí misma ni usar
los nombres reservados en derivados. El texto completo de la OFL-1.1
viaja con la fuente en el snapshot fijado (`src/web/fonts/OFL.txt`) y se
conserva en el checkout del oráculo referenciado por `compat/oracle.lock`.

## Procedencia verificable

- El recibo `compat/evidence/hdb-20/receipt.json` registra los SHA-256 de
  cada asset embebido y su igualdad byte a byte con lo que sirve el
  oráculo fijado en `GET /` y bajo sus nombres con hash.
- Un rebuild offline desde el snapshot (`bun scripts/build.ts` con
  `BACKLOG_BUILD_OUTDIR`, Bun 1.3.13 y el `node_modules` del checkout)
  reproduce el CSS y el favicon byte a byte; el JS difiere solo en la
  constante de plataforma que el build compilado del oráculo pliega
  (`process.platform === "win32"` -> `false`) y en el sufijo hash del
  nombre de chunk. Sin efecto en el navegador: la ruta de Windows solo
  se evalúa cuando existe `process`, que no ocurre en el cliente web.
  Por eso el bundle servido es el artefacto del oráculo fijado, no el
  rebuild intermedio.

# Evidencia HDB-281 (KUBE-19): servidor de equipo autenticado

Proceso explícito `hodei-boards serve-team` que compone el router
alojado existente y la API del navegador con puerta sobre un único
listener TLS, con administración separada en un listener loopback.

Reproducir (loopback temporal, sin red externa ni secretos reales;
los tokens son etiquetas sintéticas y al servidor solo llegan sus
digests SHA-256):

```sh
bash compat/evidence/hdb-281/run.sh
```

El script compila el binario, acuña un certificado desechable con
openssl, sirve una copia de la fixture `hdb16-populated` y comprueba:

- AC1: dos identidades (`alice`, `bob`) ven solo sus registros
  permitidos (`TASK-1`/`Alpha` frente a `TASK-2`/`Beta`) tanto en
  la API alojada como en la API del navegador, que comparte
  autenticador, evaluador y sumidero de auditoría.
- AC2: sin token, con token inválido, con token de administración
  como usuario y en acceso cruzado de cuenta (`carol`) todo falla
  cerrado; HTTP plano sobre el puerto TLS no responde; sin claves
  TLS el proceso sale con código 1 sin escuchar nunca.
- Administración: salud abierta solo en loopback; diagnósticos
  exigen credencial admin (ni usuarios ni anónimos), sin filtrar
  tokens, sujetos ni texto de política.
- Auditoría: un solo fichero registra actores de ambas superficies
  y denegaciones, sin ningún token en claro.

Tests comprometidos equivalentes:
`cargo test --offline -p hodei-boards --test team_server` (8 casos:
composición por ambas superficies, auditoría compartida, negativos
cerrados, administración, socket TLS real, guarda de autoridad
HTTP/2 y arranques fallidos del binario).

Límites declarados: el proveedor de identidad externo OIDC/JWT no
está cableado (el puerto `PrincipalAuthenticator` es la costura;
esta composición usa un fichero de digests gestionado por el
operador); el registro es en memoria en un solo proceso; la
terminación TLS de clúster es trabajo de HDB-293.

{{- define "hodei-boards.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- define "hodei-boards.fullname" -}}
{{- if .Values.fullnameOverride }}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- $name := default .Chart.Name .Values.nameOverride }}
{{- if contains $name .Release.Name }}
{{- .Release.Name | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- end }}
{{- end }}
{{- define "hodei-boards.labels" -}}
app.kubernetes.io/name: {{ include "hodei-boards.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end }}
{{- define "hodei-boards.selectorLabels" -}}
app.kubernetes.io/name: {{ include "hodei-boards.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}
{{- define "hodei-boards.serviceAccountName" -}}
{{- if .Values.serviceAccount.create }}
{{- default (include "hodei-boards.fullname" .) .Values.serviceAccount.name }}
{{- else }}
{{- default "default" .Values.serviceAccount.name }}
{{- end }}
{{- end }}

{{/*
Profile guards (HDB-293). JSON Schema cannot express per-profile
combinations, so every invariant that depends on the profile fails
here at render time with an actionable message; values.schema.json
pins the profile-independent shapes. The private branch re-states
the HDB-280 pins exactly; the team branch deploys serve-team and
refuses the local browser surface, an open ingress and any secret
value. deploy/helm/validate_chart.py exercises every rejection.
*/}}
{{- define "hodei-boards.validateProfile" -}}
{{- $profile := .Values.profile | default "private" }}
{{- if not (or (eq $profile "private") (eq $profile "team")) }}
{{- fail (printf "profile debe ser private o team (recibido: %s): el browser local sin puerta de autorizacion no es un perfil de despliegue" $profile) }}
{{- end }}
{{- $caps := .Values.capabilities }}
{{- if eq $profile "private" }}
{{- if not (and $caps.browserApi $caps.embeddedClient (not $caps.hostedHttpServer) (not $caps.hostedPostgresServer) (not $caps.operator) $caps.mcpStdio) }}
{{- fail "perfil private: capabilities deben ser browserApi/embeddedClient/mcpStdio=true y hostedHttpServer/hostedPostgresServer/operator=false (el binario browser local no sirve el perfil alojado)" }}
{{- end }}
{{- if .Values.authz.existingSecret }}
{{- fail "perfil private: authz.existingSecret queda vacio; ningun secreto se monta en el ensayo privado" }}
{{- end }}
{{- if .Values.team.existingSecret }}
{{- fail "perfil private: team.existingSecret debe estar vacio (el bloque team solo aplica con profile=team)" }}
{{- end }}
{{- if .Values.gateway.enabled }}
{{- fail "perfil private: Gateway API solo en profile=team (gateway.enabled=false aqui; sin Ingress abierto por defecto)" }}
{{- end }}
{{- if or (not .Values.networkPolicy.enabled) (gt (len (.Values.networkPolicy.ingress | default list)) 0) (gt (len (.Values.networkPolicy.egress | default list)) 0) }}
{{- fail "perfil private: networkPolicy deniega todo (enabled=true, ingress y egress vacios; el acceso es por port-forward)" }}
{{- end }}
{{- else }}
{{- if .Values.bootstrap }}
{{- fail "perfil team: bootstrap=true incompatible (sin init local ni browser local: restaura el checkout del proyecto en el volumen; serve-team exige proyecto existente)" }}
{{- end }}
{{- if not .Values.team.existingSecret }}
{{- fail "perfil team: team.existingSecret es obligatorio y debe nombrar el Secret existente del operador (claves identities, tls.crt, tls.key, policy.cedar); crea el Secret primero y referencia solo su nombre, nunca valores" }}
{{- end }}
{{- if not .Values.team.account }}
{{- fail "perfil team: team.account es obligatorio (cuenta propietaria de la fuente registrada)" }}
{{- end }}
{{- if not .Values.team.source }}
{{- fail "perfil team: team.source es obligatorio (fuente backlog registrada al arrancar)" }}
{{- end }}
{{- if not .Values.team.projectId }}
{{- fail "perfil team: team.projectId es obligatorio (segmento de ruta del proyecto registrado)" }}
{{- end }}
{{- if not .Values.team.publicHost }}
{{- fail "perfil team: team.publicHost es obligatorio (host que la puerta Host del navegador permite)" }}
{{- end }}
{{- if not (and $caps.browserApi $caps.embeddedClient $caps.hostedHttpServer (not $caps.hostedPostgresServer) (not $caps.operator) (not $caps.mcpStdio)) }}
{{- fail "perfil team: capabilities deben ser browserApi/embeddedClient/hostedHttpServer=true y hostedPostgresServer/operator/mcpStdio=false (hostedPostgresServer=false: PG externo declarado y aun no cableado en serve-team)" }}
{{- end }}
{{- if .Values.postgres.enabled }}
{{- fail "perfil team: postgres.enabled=true aun no cableado: serve-team compone registro en memoria y store local (HDB-281); la capa PG de HDB-286 se declara, no se finge" }}
{{- end }}
{{- if .Values.team.codeMode }}
{{- fail "perfil team: team.codeMode=false (Code Mode necesita entorno trabajador Podman ausente en el pod, HDB-289)" }}
{{- end }}
{{- if gt (len (.Values.networkPolicy.egress | default list)) 0 }}
{{- fail "perfil team: egress cerrado en esta entrega (sin PG cableado no hay salida; al cablearlo se abre solo postgres.host:postgres.port)" }}
{{- end }}
{{- if and .Values.gateway.enabled (or (not .Values.gateway.className) (not .Values.gateway.hostname)) }}
{{- fail "perfil team: gateway.enabled exige gateway.className y gateway.hostname (sin valores por defecto seguros; la entrada abre solo a peticion expresa)" }}
{{- end }}
{{- end }}
{{- end }}

{{/*
Container startup script for this chart. The OCI image entrypoint must
converge to this same script so chart and image cannot drift apart: a
fresh volume is initialized only when bootstrap is enabled, partial
data always fails loudly, an existing project is served as-is, and a
missing project without bootstrap refuses to start.
*/}}
{{- define "hodei-boards.startupScript" -}}
umask 077
cd /var/lib/hodei-boards
if [ ! -f backlog/config.yml ]; then
{{- if .Values.bootstrap }}
  test ! -e backlog && test ! -e .hodei-boards || { echo "Existing data requires recovery" >&2; exit 1; }
  hodei-boards init "Hodei Boards" --defaults --no-git --agent-instructions none
  test -s backlog/config.yml
{{- else }}
  echo "Missing project. Bootstrap or restore the volume first." >&2
  exit 1
{{- end }}
fi
exec hodei-boards browser --host 0.0.0.0 --port 6420
{{- end }}

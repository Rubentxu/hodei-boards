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

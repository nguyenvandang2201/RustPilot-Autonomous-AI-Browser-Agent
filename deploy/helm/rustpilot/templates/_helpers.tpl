{{- define "rustpilot.name" -}}{{ .Release.Name | trunc 40 | trimSuffix "-" }}{{- end -}}

{{- define "rustpilot.labels" -}}
app.kubernetes.io/part-of: rustpilot
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ .Chart.Name }}-{{ .Chart.Version }}
{{- end -}}

{{- define "rustpilot.tag" -}}{{ .Values.image.tag | default .Chart.AppVersion }}{{- end -}}

{{/* The work-queue stream the workers' consumer reads (see rp-orchestrator dist). */}}
{{- define "rustpilot.jobsStream" -}}
{{- if .Values.nats.namespace -}}RP_{{ upper .Values.nats.namespace }}_JOBS{{- else -}}RP_JOBS{{- end -}}
{{- end -}}

{{/* Environment shared by the server and the workers. */}}
{{- define "rustpilot.commonEnv" -}}
- name: RP_NATS_URL
  value: {{ .Values.nats.url | quote }}
- name: RP_NAMESPACE
  value: {{ .Values.nats.namespace | quote }}
- name: RP_NATS_REPLICAS
  value: {{ .Values.nats.replicas | quote }}
{{- if .Values.nats.credsSecret }}
- name: RP_NATS_CREDS
  value: /etc/rustpilot/nats/creds
{{- end }}
{{- if .Values.nats.tlsSecret }}
- name: RP_NATS_CA
  value: /etc/rustpilot/nats-tls/ca.crt
{{- end }}
{{- if .Values.otlpEndpoint }}
- name: OTEL_EXPORTER_OTLP_ENDPOINT
  value: {{ .Values.otlpEndpoint | quote }}
{{- end }}
{{- end -}}

{{- define "rustpilot.natsVolumes" -}}
{{- if .Values.nats.credsSecret }}
- name: nats-creds
  secret:
    secretName: {{ .Values.nats.credsSecret }}
    defaultMode: 0400
{{- end }}
{{- if .Values.nats.tlsSecret }}
- name: nats-tls
  secret:
    secretName: {{ .Values.nats.tlsSecret }}
    defaultMode: 0400
{{- end }}
{{- end -}}

{{- define "rustpilot.natsMounts" -}}
{{- if .Values.nats.credsSecret }}
- name: nats-creds
  mountPath: /etc/rustpilot/nats
  readOnly: true
{{- end }}
{{- if .Values.nats.tlsSecret }}
- name: nats-tls
  mountPath: /etc/rustpilot/nats-tls
  readOnly: true
{{- end }}
{{- end -}}

{{- define "rustpilot.secretEnv" -}}
- secretRef:
    name: {{ .Values.secrets.existingSecret }}
    optional: true
{{- end -}}

{{- define "rustpilot.containerSecurity" -}}
allowPrivilegeEscalation: false
readOnlyRootFilesystem: true
runAsNonRoot: true
runAsUser: 10001
runAsGroup: 10001
capabilities:
  drop: [ALL]
{{- end -}}

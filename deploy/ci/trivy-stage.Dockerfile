
# Appended to each release Dockerfile in CI. Scans the final root filesystem before export,
# including unpublished MR builds. Only the attestation text is copied back into the image.
FROM --platform=$BUILDPLATFORM aquasec/trivy:0.77.0@sha256:6c905f47039ccead7e05e9c452b9a880e02d5a410d7eb6b70fa71fd9f7f54a36 AS trivy
ARG SCAN_PIPELINE
RUN --mount=type=bind,from=runtime,source=/,target=/candidate \
    --mount=type=cache,id=meshuptime-trivy,target=/trivy-cache,sharing=locked \
    test -n "$SCAN_PIPELINE" && \
    trivy rootfs --cache-dir /trivy-cache --scanners vuln --severity HIGH,CRITICAL \
      --ignore-unfixed --exit-code 1 --no-progress /candidate && \
    printf '%s\n' 'Trivy: no fixable HIGH or CRITICAL findings.' > /scan-result

FROM runtime
COPY --from=trivy /scan-result /usr/share/doc/meshuptime/image-scan.txt

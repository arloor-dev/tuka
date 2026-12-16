# Runtime-only image: compile the static Linux binary on the developer machine
# first (see relay/deploy.sh). Production hosts only load/pull the image and
# never run a compiler or copy source code.
FROM scratch
COPY --chmod=0755 build/tuka-relay /tuka-relay
USER 65532:65532
ENTRYPOINT ["/tuka-relay"]

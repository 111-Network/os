# install.111.network and the site mirror (channel/server.py): the packages an install fetches, baked in; the releases are
# mounted read-only when it runs.
ARG BASE
FROM ${BASE}
COPY --from=mirror / /srv/mirror/
COPY channel/server.py /srv/server.py
ENTRYPOINT ["python3", "-I", "-u", "/srv/server.py"]

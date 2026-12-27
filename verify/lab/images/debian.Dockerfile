# A fresh Debian 12 as a minimal install leaves it: systemd, sudo, curl. No python, no iw: the installer brings those.
# Targets: node (the machine), packages (/: the packages and wheels an install on it fetches, for the site mirror).
ARG BASE
FROM ${BASE} AS base
RUN apt-get update -qq \
  && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
    systemd systemd-sysv udev dbus sudo curl ca-certificates iproute2 iputils-ping procps >/dev/null \
  && rm -rf /var/lib/apt/lists/* /var/cache/apt/archives/*.deb

FROM base AS fetch
COPY --from=locks / /locks/
RUN --mount=type=secret,id=ca set -eu; mkdir -p /out/debian/partial; apt-get update -qq; \
  apt-get install -y -qq --download-only --reinstall -o Dir::Cache::archives=/out/debian \
    python3 python3-venv iw ca-certificates >/dev/null; \
  DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends apt-utils python3-venv >/dev/null; \
  cd /out/debian; rm -rf partial lock; apt-ftparchive packages . >Packages; \
  sh /locks/wheels /out/pypi

FROM scratch AS packages
COPY --from=fetch /out/ /

FROM base AS node
RUN systemctl mask systemd-udevd.service systemd-udevd-kernel.socket systemd-udevd-control.socket \
    systemd-networkd-wait-online.service getty.target console-getty.service
COPY node/ /usr/local/lib/lab111/
RUN rm -f /etc/apt/sources.list.d/* \
  && printf 'deb [trusted=yes] http://mirror.lab111/debian ./\n' >/etc/apt/sources.list.d/lab111.list \
  && sh /usr/local/lib/lab111/prepare
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/local/lib/lab111/boot"]

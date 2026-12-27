# A fresh Fedora as a minimal install leaves it: systemd, sudo, curl. No python, no iw: the installer brings those.
# Targets: node (the machine), packages (/: the packages and wheels an install on it fetches, for the site mirror).
ARG BASE
FROM ${BASE} AS base
RUN --mount=type=secret,id=ca set -eu; if [ -s /run/secrets/ca ]; then set -- --setopt=sslcacert=/run/secrets/ca; fi; \
  dnf -y -q "$@" install systemd sudo curl iproute iputils procps-ng hostname tar; dnf -q clean all

FROM base AS fetch
COPY --from=locks / /locks/
RUN --mount=type=secret,id=ca set -eu; if [ -s /run/secrets/ca ]; then set -- --setopt=sslcacert=/run/secrets/ca; fi; \
  mkdir -p /out/fedora; \
  dnf -y -q "$@" download --resolve --alldeps --destdir /out/fedora python3 iw ca-certificates; \
  dnf -y -q "$@" install createrepo_c python3; createrepo_c -q /out/fedora; \
  sh /locks/wheels /out/pypi

FROM scratch AS packages
COPY --from=fetch /out/ /

FROM base AS node
RUN systemctl mask systemd-udevd.service systemd-udevd-kernel.socket systemd-udevd-control.socket \
    systemd-networkd-wait-online.service getty.target console-getty.service systemd-resolved.service \
    systemd-homed.service
COPY node/ /usr/local/lib/lab111/
RUN rm -f /etc/yum.repos.d/*.repo \
  && printf '[lab111]\nname=lab111\nbaseurl=http://mirror.lab111/fedora/\nenabled=1\ngpgcheck=0\n' >/etc/yum.repos.d/lab111.repo \
  && sh /usr/local/lib/lab111/prepare
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/local/lib/lab111/boot"]

# A current Arch as pacstrap leaves it: systemd, sudo, curl. No python, no iw: the installer brings those.
# Targets: node (the machine), packages (/: the packages and wheels an install on it fetches, for the site mirror).
ARG BASE
FROM ${BASE} AS base
RUN pacman -Syu --noconfirm --needed systemd sudo curl iproute2 iputils procps-ng inetutils >/dev/null \
  && pacman -Scc --noconfirm >/dev/null && rm -f /var/lib/pacman/sync/*

FROM base AS fetch
COPY --from=locks / /locks/
RUN --mount=type=secret,id=ca set -eu; mkdir -p /out/arch; pacman -Sy --noconfirm >/dev/null; \
  pacman -Sw --noconfirm --cachedir /out/arch python iw ca-certificates >/dev/null; \
  rm -f /out/arch/*.sig; repo-add -q /out/arch/lab111.db.tar.gz /out/arch/*.pkg.tar.zst; \
  pacman -S --noconfirm --needed python >/dev/null; \
  sh /locks/wheels /out/pypi

FROM scratch AS packages
COPY --from=fetch /out/ /

FROM base AS node
RUN systemctl mask systemd-udevd.service systemd-udevd-kernel.socket systemd-udevd-control.socket \
    systemd-networkd-wait-online.service getty.target console-getty.service systemd-resolved.service \
    systemd-homed.service systemd-userdbd.socket
COPY node/ /usr/local/lib/lab111/
RUN sed -i '/^\[core\]/,$d' /etc/pacman.conf \
  && printf '[lab111]\nSigLevel = Optional TrustAll\nServer = http://mirror.lab111/arch\n' >>/etc/pacman.conf \
  && sh /usr/local/lib/lab111/prepare
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/local/lib/lab111/boot"]

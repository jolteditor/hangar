FROM ubuntu:26.04
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        bash-completion ca-certificates curl dbus dbus-user-session git iproute2 iptables iputils-ping less \
        libpam-systemd nano openssh-client procps sudo systemd systemd-sysv xz-utils \
    && rm -rf /var/lib/apt/lists/* \
    && userdel --remove ubuntu

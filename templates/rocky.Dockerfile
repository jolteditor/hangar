FROM rockylinux/rockylinux:10
RUN dnf install -y \
        bash-completion ca-certificates curl dbus findutils git hostname iproute iputils less nano \
        openssh-clients procps-ng shadow-utils sudo systemd systemd-pam tar which xz \
    && dnf clean all

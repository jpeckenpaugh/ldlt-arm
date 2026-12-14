# Linux 3.19.8 builder for the Lodolite Brix (Rust Brix).
#
# 3.19 is the last 3.x kernel. It still has NWFPE/OABI compatibility for the
# existing FPA initramfs and predates the 4.x VEXPRESS/arch-timer changes, so it
# is the lowest-risk "newer kernel" hop before 4.20.
#
# Debian stretch ships GCC 6.3 with the armel cross toolchain. 3.19 needs a
# small compiler-gcc6.h compatibility shim, added by the build script.
#
# The initramfs BusyBox is built separately with a musl armel cross toolchain:
# static, EABI soft-float, -Oz/stripped, and a small applet set.

FROM --platform=linux/amd64 debian:stretch-slim

ENV DEBIAN_FRONTEND=noninteractive \
    LANG=C.UTF-8

RUN set -eux; \
    printf '%s\n' \
        'deb http://archive.debian.org/debian stretch main' \
        'deb http://archive.debian.org/debian-security stretch/updates main' \
        > /etc/apt/sources.list; \
    apt-get -o Acquire::Check-Valid-Until=false update; \
    apt-get install -y --no-install-recommends \
        build-essential \
        gcc-arm-linux-gnueabi \
        libc6-dev-armel-cross \
        bc \
        bison \
        bzip2 \
        flex \
        libssl-dev \
        libelf-dev \
        lzop \
        cpio \
        device-tree-compiler \
        xz-utils \
        wget \
        ca-certificates \
        file \
        make; \
    rm -rf /var/lib/apt/lists/*

RUN arm-linux-gnueabi-gcc --version | head -n 1 > /etc/brix-linux-toolchain.txt \
 && cat /etc/brix-linux-toolchain.txt

# BusyBox 1.38.0 + musl armel cross toolchain for the initramfs.
RUN set -eux; \
    wget -q -O /tmp/busybox-1.38.0.tar.bz2 \
        https://busybox.net/downloads/busybox-1.38.0.tar.bz2; \
    echo '34f9ea6ff8636f2c9241153b9114eefa9e65674a45318ae1ef95bb5f31c53bb2  /tmp/busybox-1.38.0.tar.bz2' \
        | sha256sum -c -; \
    mkdir -p /opt/busybox-src; \
    tar -xjf /tmp/busybox-1.38.0.tar.bz2 -C /opt/busybox-src; \
    wget -q -O /tmp/arm-linux-musleabi-cross.tgz \
        https://musl.cc/arm-linux-musleabi-cross.tgz; \
    echo 'd70c607101fee5330083463feacf5992892a85b826d1626094500e0c37ec7d25  /tmp/arm-linux-musleabi-cross.tgz' \
        | sha256sum -c -; \
    mkdir -p /opt/musl; \
    tar -xzf /tmp/arm-linux-musleabi-cross.tgz -C /opt/musl --strip-components=1; \
    rm -f /tmp/busybox-1.38.0.tar.bz2 /tmp/arm-linux-musleabi-cross.tgz; \
    { \
        echo "busybox: 1.38.0"; \
        echo "musl cross: $(/opt/musl/bin/arm-linux-musleabi-gcc --version | head -n 1)"; \
    } > /etc/busybox-toolchain.txt; \
    cat /etc/busybox-toolchain.txt

WORKDIR /work

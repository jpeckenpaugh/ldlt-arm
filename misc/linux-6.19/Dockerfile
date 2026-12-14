# Linux 6.19.14 builder for the Lodolite Brix (Rust Brix).
#
# 6.19 raises the minimum compiler to GCC 8.1 (checked in
# scripts/Kconfig.include), so the Debian stretch/GCC 6.3 image used by
# 3.19/4.19/5.15 cannot build it. Debian bullseye ships GCC 10 and
# binutils 2.35, both comfortably above the kernel's minimum.
#
# The initramfs is not built here: build.sh reuses the 3.19 BusyBox 1.38.0
# EABI rootfs, which is kernel-independent.

FROM --platform=linux/amd64 debian:bullseye-slim

ENV DEBIAN_FRONTEND=noninteractive \
    LANG=C.UTF-8

RUN set -eux; \
    printf '%s\n' \
        'deb http://archive.debian.org/debian bullseye main' \
        'deb http://archive.debian.org/debian-security bullseye-security main' \
        > /etc/apt/sources.list; \
    apt-get -o Acquire::Check-Valid-Until=false -o Acquire::Check-Date=false update; \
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
        make \
        python3; \
    rm -rf /var/lib/apt/lists/*

RUN arm-linux-gnueabi-gcc --version | head -n 1 > /etc/brix-linux-toolchain.txt \
 && arm-linux-gnueabi-ld --version | head -n 1 >> /etc/brix-linux-toolchain.txt \
 && cat /etc/brix-linux-toolchain.txt

WORKDIR /work

FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
    bc binutils bison build-essential bzip2 ca-certificates chrpath cpio device-tree-compiler diffstat \
    file flex gawk gcc-arm-linux-gnueabihf git gzip iproute2 iputils-ping libelf-dev liblz4-tool \
    kmod libncurses-dev libssl-dev locales patch perl procps python3 python3-pexpect \
    python3-pip python3-venv python3-websockets rpcsvc-proto rsync socat texinfo u-boot-tools unzip util-linux \
    wget xz-utils zstd \
    && rm -rf /var/lib/apt/lists/* \
    && localedef -i en_US -f UTF-8 en_US.UTF-8

ENV LANG=en_US.UTF-8 LC_ALL=en_US.UTF-8
RUN useradd --create-home --uid 1000 builder
USER builder
WORKDIR /work

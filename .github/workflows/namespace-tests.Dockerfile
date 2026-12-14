FROM docker.io/library/ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    build-essential pkg-config curl ca-certificates git rustup \
    libwayland-dev libxkbcommon-dev libfontconfig1-dev fonts-dejavu-core \
    libglib2.0-dev libpoppler-glib-dev libcairo2-dev libheif-dev libarchive-dev \
    libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
    gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
    libcurl4-openssl-dev libssl-dev python3 bubblewrap dbus-daemon tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 20000 builder
USER builder
ENV CARGO_HOME=/home/builder/.cargo CARGO_TARGET_DIR=/home/builder/target \
    CARGO_BUILD_JOBS=8 TMPDIR=/home/builder/tmp ICED_TEST_BACKEND=software \
    NATIVE_APP=files
RUN rustup toolchain install 1.99.1 --profile minimal --component rustfmt,clippy --no-self-update \
    && rustup default 1.99.1 && mkdir -p "$TMPDIR" && chmod 700 "$TMPDIR"
COPY --chown=builder:builder . /home/builder/app
COPY --chown=builder:builder .github/workflows/namespace-test.sh /home/builder/namespace-test.sh
RUN cd /home/builder/app && cargo fetch --locked
WORKDIR /home/builder/app
ENTRYPOINT ["bash", "/home/builder/namespace-test.sh"]

# Сервер Horizon (Minecraft 26.3 на Rust) для Northflank.
# Собирается из исходников форка строго на коммите HORIZON_COMMIT: он совпадает с официальной
# сборкой nightly-2026-11-22-f1bb66f (адрес коммита в git вычисляется из содержимого).
# Контекст сборки — папка server/:  docker build -t horizon-server server/
# Файлы Minecraft в образ не кладутся: entrypoint.sh скачивает их с Mojang на диск /data при первом старте.

FROM rust:1-slim-bookworm AS build
ARG HORIZON_COMMIT=f1bb66f353cf67f2aa4665293fc75c8d91186fc7
ARG HORIZON_REPO=https://github.com/axqmx3/horizon.git
RUN apt-get update \
    && apt-get install -y --no-install-recommends git ca-certificates pkg-config \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
RUN git init -q \
    && git remote add origin "$HORIZON_REPO" \
    && git fetch -q --depth 1 origin "$HORIZON_COMMIT" \
    && git checkout -q FETCH_HEAD \
    && test "$(git rev-parse HEAD)" = "$HORIZON_COMMIT"
# Серверная сборка игры (без звука и контроллеров), сервер и подготовка файлов — как в packaging/server/Dockerfile.
RUN cargo build --release --locked -p horizon-game --no-default-features --bin horizon-client \
    && cargo build --release --locked -p horizon-server --bin horizon-server \
    && cargo build --release --locked -p horizon-prepare --bin horizon-prepare \
    && mkdir -p /out/crates \
    && cp target/release/horizon-client /out/horizon-engine \
    && cp target/release/horizon-server target/release/horizon-prepare research-lock.json /out/ \
    && cp -R crates/horizon-prepare /out/crates/

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends python3 ca-certificates util-linux \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --home-dir /data --shell /usr/sbin/nologin horizon \
    && mkdir -p /data /opt/horizon/.local \
    && chown horizon:horizon /data /opt/horizon/.local
COPY --from=build /out/ /opt/horizon/
RUN ln -s horizon-engine /opt/horizon/horizon-client \
    && for b in horizon-engine horizon-server horizon-prepare; do \
         if ldd "/opt/horizon/$b" | grep 'not found'; then echo "у $b нет библиотек" >&2; exit 1; fi; \
       done
# Готовые Java-модули подготовки из подписанного релиза Horizon (LGPL-3.0, см. horizon-release/LICENSE).
COPY horizon-release/exporters /opt/horizon/exporters
COPY horizon-release/LICENSE /opt/horizon/LICENSE
COPY fetch_mc.py entrypoint.sh /opt/horizon/
RUN chmod 755 /opt/horizon/entrypoint.sh
ENV PATH=/opt/horizon:$PATH \
    HORIZON_NO_AUDIO=1 \
    MIMALLOC_ALLOW_THP=0
WORKDIR /data
VOLUME /data
EXPOSE 25565
# Стартуем от root только ради chown тома /data; entrypoint.sh сразу переходит на пользователя horizon.
STOPSIGNAL SIGTERM
CMD ["/opt/horizon/entrypoint.sh"]

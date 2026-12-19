#!/usr/bin/env bash
# Sobe/derruba um Redis de teste isolado para desenvolvimento e testes de
# integração do suga-redis. Container: suga-redis-test, porta 127.0.0.1:6399.
#
# Este é o ÚNICO lugar do repositório onde FLUSHALL pode aparecer, e mesmo
# assim só contra os containers de teste (porta 6399 e cluster 7300–7302).
# Em qualquer outro lugar do suga-redis, KEYS, FLUSHALL e FLUSHDB são proibidos.
#
# Há um segundo container, `suga-redis-cluster-test`, com um cluster de três
# primários (7300–7302). É UM container só, com três redis-server dentro: os
# nós precisam se achar em 127.0.0.1 e, no macOS, o IP interno de um container
# não é alcançável do host. (7000 não serve: o AirPlay do macOS ocupa.)
#
# `cluster-tls-up` sobe um terceiro container, `suga-redis-cluster-tls-test`,
# com o mesmo desenho (três primários, 7400–7402) mas só com porta TLS e
# `tls-cluster yes`, e um certificado autoassinado gerado aqui mesmo com
# `openssl` (SAN IP:127.0.0.1). O app só confia nas raízes webpki; o teste do
# cluster TLS liga `#insecure` na URL, e só sob `cfg(test)`.
set -euo pipefail

CONTAINER_NAME="suga-redis-test"
TEST_PORT="6399"
TEST_HOST="127.0.0.1"
REDIS_IMAGE="redis:7-alpine"

CLUSTER_CONTAINER="suga-redis-cluster-test"
CLUSTER_PORTS=(7300 7301 7302)

TLS_CLUSTER_CONTAINER="suga-redis-cluster-tls-test"
TLS_CLUSTER_PORTS=(7400 7401 7402)

usage() {
    echo "Uso: $0 {up|down|reset|cluster-up|cluster-down|cluster-reset|cluster-tls-up|cluster-tls-down}" >&2
    exit 1
}

container_exists() {
    docker ps -a --format '{{.Names}}' | grep -Fxq "${CONTAINER_NAME}"
}

container_running() {
    docker ps --format '{{.Names}}' | grep -Fxq "${CONTAINER_NAME}"
}

up() {
    if container_running; then
        echo "Container ${CONTAINER_NAME} já está rodando em ${TEST_HOST}:${TEST_PORT}."
        return 0
    fi

    if container_exists; then
        echo "Removendo container parado ${CONTAINER_NAME}..."
        docker rm "${CONTAINER_NAME}" >/dev/null
    fi

    echo "Subindo ${CONTAINER_NAME} (${REDIS_IMAGE}) em ${TEST_HOST}:${TEST_PORT}..."
    docker run -d \
        --name "${CONTAINER_NAME}" \
        -p "${TEST_HOST}:${TEST_PORT}:6379" \
        "${REDIS_IMAGE}" >/dev/null
    echo "Container ${CONTAINER_NAME} no ar."
}

down() {
    if container_exists; then
        echo "Removendo ${CONTAINER_NAME}..."
        docker rm -f "${CONTAINER_NAME}" >/dev/null
        echo "Container ${CONTAINER_NAME} removido."
    else
        echo "Container ${CONTAINER_NAME} não existe."
    fi
}

reset() {
    if ! container_running; then
        echo "Container ${CONTAINER_NAME} não está rodando. Rode '$0 up' primeiro." >&2
        exit 1
    fi

    echo "Limpando dados do container de teste ${CONTAINER_NAME} (porta ${TEST_PORT})..."
    docker exec "${CONTAINER_NAME}" redis-cli FLUSHALL >/dev/null
    echo "Container de teste limpo."
}

cluster_running() {
    docker ps --format '{{.Names}}' | grep -Fxq "${CLUSTER_CONTAINER}"
}

cluster_state_ok() {
    # `grep` sem `-q`: com `pipefail`, o `-q` sai no primeiro acerto e o
    # `redis-cli` pode morrer de SIGPIPE, o que faz o pipeline "falhar".
    docker exec "${CLUSTER_CONTAINER}" redis-cli -p "${CLUSTER_PORTS[0]}" cluster info 2>/dev/null \
        | grep 'cluster_state:ok' >/dev/null
}

# Usuários ACL de teste, em cada nó (o ACL não se propaga pelo cluster).
# Idempotente: roda também quando o cluster já estava no ar.
#   semcluster: sem o comando CLUSTER ("o cluster existe mas este usuário
#               não pode perguntar por ele").
#   seminfo: sem INFO, com CLUSTER (a detecção sonda CLUSTER SLOTS).
#   semnada: sem INFO nem CLUSTER (cluster que não dá para detectar).
cluster_acl_users() {
    for port in "${CLUSTER_PORTS[@]}"; do
        docker exec "${CLUSTER_CONTAINER}" redis-cli -p "${port}" \
            ACL SETUSER semcluster reset on '>semcluster' '~*' '&*' '+@all' '-cluster' >/dev/null
        docker exec "${CLUSTER_CONTAINER}" redis-cli -p "${port}" \
            ACL SETUSER seminfo reset on '>seminfo' '~*' '&*' '+@all' '-info' >/dev/null
        docker exec "${CLUSTER_CONTAINER}" redis-cli -p "${port}" \
            ACL SETUSER semnada reset on '>semnada' '~*' '&*' '+@all' '-info' '-cluster' >/dev/null
    done
}

cluster_up() {
    if cluster_running && cluster_state_ok; then
        cluster_acl_users
        echo "Cluster ${CLUSTER_CONTAINER} já está no ar em 127.0.0.1:${CLUSTER_PORTS[0]}-${CLUSTER_PORTS[2]}."
        return 0
    fi

    docker rm -f "${CLUSTER_CONTAINER}" >/dev/null 2>&1 || true

    echo "Subindo ${CLUSTER_CONTAINER} (${REDIS_IMAGE}) com três nós..."
    local publish=() starts=""
    for port in "${CLUSTER_PORTS[@]}"; do
        publish+=(-p "127.0.0.1:${port}:${port}")
        starts+="redis-server --port ${port} --cluster-enabled yes --cluster-announce-ip 127.0.0.1 --cluster-config-file nodes-${port}.conf --appendonly no --daemonize yes >/dev/null; "
    done
    docker run -d \
        --name "${CLUSTER_CONTAINER}" \
        "${publish[@]}" \
        --entrypoint sh \
        "${REDIS_IMAGE}" \
        -c "cd /data && ${starts} sleep infinity" >/dev/null

    local nodes=()
    for port in "${CLUSTER_PORTS[@]}"; do
        nodes+=("127.0.0.1:${port}")
        local tries=0
        until docker exec "${CLUSTER_CONTAINER}" redis-cli -p "${port}" ping >/dev/null 2>&1; do
            tries=$((tries + 1))
            if [ "${tries}" -gt 50 ]; then
                echo "Nó ${port} não respondeu." >&2
                exit 1
            fi
            sleep 0.2
        done
    done

    docker exec "${CLUSTER_CONTAINER}" redis-cli --cluster create "${nodes[@]}" \
        --cluster-replicas 0 --cluster-yes >/dev/null

    local tries=0
    until cluster_state_ok; do
        tries=$((tries + 1))
        if [ "${tries}" -gt 100 ]; then
            echo "O cluster não chegou a cluster_state:ok." >&2
            exit 1
        fi
        sleep 0.2
    done

    cluster_acl_users
    echo "Cluster ${CLUSTER_CONTAINER} no ar (cluster_state:ok)."
}

cluster_down() {
    if docker ps -a --format '{{.Names}}' | grep -Fxq "${CLUSTER_CONTAINER}"; then
        docker rm -f "${CLUSTER_CONTAINER}" >/dev/null
        echo "Container ${CLUSTER_CONTAINER} removido."
    else
        echo "Container ${CLUSTER_CONTAINER} não existe."
    fi
}

cluster_reset() {
    if ! cluster_running; then
        echo "Cluster não está rodando. Rode '$0 cluster-up' primeiro." >&2
        exit 1
    fi
    for port in "${CLUSTER_PORTS[@]}"; do
        docker exec "${CLUSTER_CONTAINER}" redis-cli -p "${port}" FLUSHALL >/dev/null
    done
    echo "Cluster de teste limpo."
}

tls_cluster_running() {
    docker ps --format '{{.Names}}' | grep -Fxq "${TLS_CLUSTER_CONTAINER}"
}

# redis-cli dentro do container TLS: porta TLS, certificado autoassinado.
tls_cli() {
    local port="$1"
    shift
    docker exec "${TLS_CLUSTER_CONTAINER}" redis-cli --tls --cacert /tls/cert.pem -p "${port}" "$@"
}

tls_cluster_state_ok() {
    tls_cli "${TLS_CLUSTER_PORTS[0]}" cluster info 2>/dev/null | grep 'cluster_state:ok' >/dev/null
}

cluster_tls_up() {
    if tls_cluster_running && tls_cluster_state_ok; then
        echo "Cluster ${TLS_CLUSTER_CONTAINER} já está no ar em 127.0.0.1:${TLS_CLUSTER_PORTS[0]}-${TLS_CLUSTER_PORTS[2]} (TLS)."
        return 0
    fi

    docker rm -f "${TLS_CLUSTER_CONTAINER}" >/dev/null 2>&1 || true

    local certdir openssl_err
    certdir="$(mktemp -d)"
    # Apaga o diretório ao sair da função, por qualquer caminho: `return`
    # (RETURN) ou `exit` por erro no meio (EXIT). O próprio trap se desarma:
    # global, ele valeria para as outras funções, onde `certdir` não existe.
    trap 'rm -rf "${certdir:-}"; trap - RETURN EXIT' RETURN EXIT
    if ! openssl_err="$(openssl req -x509 -newkey rsa:2048 -nodes -days 30 \
        -keyout "${certdir}/key.pem" -out "${certdir}/cert.pem" \
        -subj "/CN=127.0.0.1" -addext "subjectAltName=IP:127.0.0.1" 2>&1 >/dev/null)"; then
        echo "openssl não gerou o certificado de teste:" >&2
        echo "${openssl_err}" >&2
        exit 1
    fi
    # Usuário do redis dentro do container precisa ler a chave.
    chmod 644 "${certdir}/key.pem" "${certdir}/cert.pem"

    echo "Subindo ${TLS_CLUSTER_CONTAINER} (${REDIS_IMAGE}) com três nós TLS..."
    local publish=() starts=""
    for port in "${TLS_CLUSTER_PORTS[@]}"; do
        publish+=(-p "127.0.0.1:${port}:${port}")
        starts+="redis-server --port 0 --tls-port ${port} --tls-cluster yes --tls-replication yes --tls-auth-clients no --tls-cert-file /tls/cert.pem --tls-key-file /tls/key.pem --tls-ca-cert-file /tls/cert.pem --cluster-enabled yes --cluster-announce-ip 127.0.0.1 --cluster-config-file nodes-${port}.conf --appendonly no --daemonize yes >/dev/null; "
    done
    docker create \
        --name "${TLS_CLUSTER_CONTAINER}" \
        "${publish[@]}" \
        --entrypoint sh \
        "${REDIS_IMAGE}" \
        -c "cd /data && ${starts} sleep infinity" >/dev/null
    docker cp "${certdir}" "${TLS_CLUSTER_CONTAINER}:/tls"
    docker start "${TLS_CLUSTER_CONTAINER}" >/dev/null

    local nodes=()
    for port in "${TLS_CLUSTER_PORTS[@]}"; do
        nodes+=("127.0.0.1:${port}")
        local tries=0
        until tls_cli "${port}" ping >/dev/null 2>&1; do
            tries=$((tries + 1))
            if [ "${tries}" -gt 50 ]; then
                echo "Nó TLS ${port} não respondeu." >&2
                exit 1
            fi
            sleep 0.2
        done
    done

    docker exec "${TLS_CLUSTER_CONTAINER}" redis-cli --tls --cacert /tls/cert.pem \
        --cluster create "${nodes[@]}" --cluster-replicas 0 --cluster-yes >/dev/null

    local tries=0
    until tls_cluster_state_ok; do
        tries=$((tries + 1))
        if [ "${tries}" -gt 100 ]; then
            echo "O cluster TLS não chegou a cluster_state:ok." >&2
            exit 1
        fi
        sleep 0.2
    done
    echo "Cluster ${TLS_CLUSTER_CONTAINER} no ar (TLS, cluster_state:ok)."
}

cluster_tls_down() {
    if docker ps -a --format '{{.Names}}' | grep -Fxq "${TLS_CLUSTER_CONTAINER}"; then
        docker rm -f "${TLS_CLUSTER_CONTAINER}" >/dev/null
        echo "Container ${TLS_CLUSTER_CONTAINER} removido."
    else
        echo "Container ${TLS_CLUSTER_CONTAINER} não existe."
    fi
}

command="${1:-}"
case "${command}" in
    up)
        up
        ;;
    down)
        down
        ;;
    reset)
        reset
        ;;
    cluster-up)
        cluster_up
        ;;
    cluster-down)
        cluster_down
        ;;
    cluster-reset)
        cluster_reset
        ;;
    cluster-tls-up)
        cluster_tls_up
        ;;
    cluster-tls-down)
        cluster_tls_down
        ;;
    *)
        usage
        ;;
esac

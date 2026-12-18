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
set -euo pipefail

CONTAINER_NAME="suga-redis-test"
TEST_PORT="6399"
TEST_HOST="127.0.0.1"
REDIS_IMAGE="redis:7-alpine"

CLUSTER_CONTAINER="suga-redis-cluster-test"
CLUSTER_PORTS=(7300 7301 7302)

usage() {
    echo "Uso: $0 {up|down|reset|cluster-up|cluster-down|cluster-reset}" >&2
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
    docker exec "${CLUSTER_CONTAINER}" redis-cli -p "${CLUSTER_PORTS[0]}" cluster info 2>/dev/null \
        | grep -q 'cluster_state:ok'
}

cluster_up() {
    if cluster_running && cluster_state_ok; then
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

    # Usuário ACL sem o comando CLUSTER, para exercitar o caso "o cluster
    # existe mas este usuário não pode perguntar por ele".
    for port in "${CLUSTER_PORTS[@]}"; do
        docker exec "${CLUSTER_CONTAINER}" redis-cli -p "${port}" \
            ACL SETUSER semcluster on '>semcluster' '~*' '+@all' '-cluster' >/dev/null
    done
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
    *)
        usage
        ;;
esac

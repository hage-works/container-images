#!/usr/bin/env bash
# 作業場のイメージを、Kubernetes の Pod と同じ条件（root に戻れない、鍵は外から）で動かし、SSH で入って check.sh を流す。
# 使い方: ./test-workspace.sh <イメージ> <check.sh>
set -euo pipefail

image="$1"
check="$2"
work="$(mktemp -d)"
name="workspace-test-$$"
finish() {
  local code=$?
  if [ "${code}" -ne 0 ]; then
    docker logs --tail 60 "${name}" || true
    docker exec "${name}" sh -c 'tail -n 20 /var/log/supervisor/sshd*.log' || true
  fi
  docker rm --force --volumes "${name}" >/dev/null 2>&1 || true
  rm -rf "${work}" 2>/dev/null || sudo rm -rf "${work}"
}
trap finish EXIT

# 配るイメージに、鍵が入っていない
docker run --rm --entrypoint bash "${image}" -c '
  found="$(find /etc/ssh /etc/mdc-sshd* /var/lib/mdc-sshd /home /root -name "ssh_host_*key" -o -name id_rsa -o -name id_ecdsa -o -name id_ed25519 -o -name authorized_keys 2>/dev/null)"
  [ -z "${found}" ] || { echo "イメージに鍵がある: ${found}"; exit 1; }'

mkdir "${work}/host"
ssh-keygen -q -t ed25519 -N '' -C '' -f "${work}/host/ssh_host_ed25519_key"
ssh-keygen -q -t ed25519 -N '' -C '' -f "${work}/user"
chmod 755 "${work}" "${work}/host"
# Kubernetes の Secret と同じく、持ち主を root にする（違うと sshd が公開鍵を断る）
sudo chown root:root "${work}/user.pub" "${work}/host/ssh_host_ed25519_key"
started="$(date +%s)"
docker run --detach --name "${name}" --security-opt no-new-privileges --memory 4g \
  --env UNAME=mdc --env GNAME=mdc --env MDC_REPO_ROOT=workspace --env MDC_SSHD_PORT=2222 --env PROCESS_COMPOSE_PORT=8079 \
  --volume "${work}/host:/etc/mdc-sshd-host-keys:ro" --volume "${work}/user.pub:/etc/mdc-sshd/authorized_keys:ro" \
  --publish 127.0.0.1::2222 "${image}" >/dev/null
port="$(docker port "${name}" 2222/tcp | head -1 | cut -d: -f2)"
echo "[127.0.0.1]:${port} $(cut -d ' ' -f 1,2 "${work}/host/ssh_host_ed25519_key.pub")" > "${work}/known_hosts"
enter() { ssh -i "${work}/user" -p "${port}" -o BatchMode=yes -o ConnectTimeout=3 -o StrictHostKeyChecking=yes -o "UserKnownHostsFile=${work}/known_hosts" mdc@127.0.0.1 "$@"; }

for _ in $(seq 90); do enter true 2>/dev/null && break; sleep 1; done
# 余計な文が混ざらず、利用者 mdc で、root には戻れない
[ "$(enter 'id -un')" = mdc ]
[ "$(enter 'grep NoNewPrivs /proc/self/status | cut -f2')" = 1 ]
echo "SSH で入れた（起動から $(( $(date +%s) - started )) 秒、メモリ $(docker stats --no-stream --format '{{.MemUsage}}' "${name}")）"
enter 'bash -s' < "${check}"
echo "通った: ${image}"

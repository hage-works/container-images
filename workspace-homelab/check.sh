# 作業場の中で、bash が利用者 mdc として動かす。道具がそろい、どれも本当に動くことを、小さな見本で確かめる。
set -euo pipefail
node --version; go version; kustomize version; ansible-playbook --version | head -1; ansible-lint --version
mkdir -p /workspace/sample && cd /workspace/sample
printf -- '- name: 見本\n  hosts: localhost\n  gather_facts: false\n  tasks:\n    - name: 何もしない\n      ansible.builtin.debug:\n        msg: ok\n' > site.yml
ansible-playbook --inventory localhost, --connection local site.yml
ansible-lint --offline site.yml
ansible-doc --type module community.general.ufw ansible.posix.sysctl community.crypto.openssh_keypair >/dev/null
go mod init example.com/sample && printf 'package sample\n\nimport "testing"\n\nfunc TestOK(t *testing.T) {}\n' > ok_test.go && go test ./...
printf 'resources: [pod.yaml]\n' > kustomization.yaml && printf 'apiVersion: v1\nkind: Pod\nmetadata: {name: a}\n' > pod.yaml && kustomize build . >/dev/null

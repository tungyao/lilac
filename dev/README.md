# 本地联调环境

- `./dev/local_sshd.sh`：在 `127.0.0.1:2222` 启动本地 OpenSSH 测试服务器（用户 `lilac`，密码 `lilac-test-pass`，密钥 `/tmp/opencode/sshd/client_ed25519`，SFTP 子系统为 `/usr/lib/openssh/sftp-server`）。`LILAC_TEST_SOCKS=1 ./dev/local_sshd.sh` 额外经 `ssh -D 127.0.0.1:1080` 起一个真实 SOCKS5 上游代理。
- 主机密钥/客户端密钥/日志都在 `/tmp/opencode/sshd/`，不进入仓库。
- 本仓库手工冒烟：`ssh -i /tmp/opencode/sshd/client_ed25519 -p 2222 -o UserKnownHostsFile=/tmp/opencode/sshd/known_hosts -o StrictHostKeyChecking=no lilac@127.0.0.1`。
- 数据目录可用 `LILAC_DATA_DIR` 指向 `/tmp/opencode/lilac-data` 避免污染真实用户数据。

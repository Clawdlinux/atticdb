# Live bench dashboard

Prometheus and Grafana for watching a bench run on 1 Linux VM. It's not for production. It needs Docker with Compose.

On the VM, with AtticDB serving from `/mnt/nvme/z`:

```sh
cd bench/monitoring
export ATTICDB_SOCKET_DIR=/mnt/nvme/z   # `down` needs it too
docker compose up -d
```

From your machine, then open http://localhost:3000:

```sh
ssh -N -L 3000:127.0.0.1:3000 <user>@<vm>
```

Grafana has no login. Every port is on 127.0.0.1, so keep it that way.

**Run `docker compose down` before you measure.** With the stack up, 16 writers on local NVMe dropped from 55.8k to 30.2k acks/s (October 2026). Take published numbers from `atticdb load`, not from these panels.

#!/usr/bin/env python3
"""Real 3-Node Multi-Host HA etcd Raft Quorum Failover & Repair Proof (Phase 2).
Orchestrates 3 separate physical Debian VMs:
  - n1: 51.91.166.69
  - n2: 148.113.59.53
  - n3: 148.113.37.132
Proves:
  1. 3/3 healthy quorum & cross-host replicated writes
  2. 1-node kill (n3 down) -> 2/3 quorum continues accepting writes
  3. 2-node loss (n2+n3 down) -> minority n1 refuses writes (zero split-brain)
  4. Node rejoin (n2+n3 restarted) -> Raft catch-up & 3/3 convergence
"""
import json, os, pathlib, subprocess, sys, time

KEY = str(pathlib.Path.home() / ".ssh/basab1")
NODES = [
    ("n1", "51.91.166.69"),
    ("n2", "148.113.59.53"),
    ("n3", "148.113.37.132"),
]
CPORT = 23791
PPORT = 23801
INITIAL = ",".join(f"{name}=http://{ip}:{PPORT}" for name, ip in NODES)
ENDPOINTS = ",".join(f"http://{ip}:{CPORT}" for _, ip in NODES)

def ssh(ip, cmd, timeout=30, check=True):
    p = subprocess.run(
        ["ssh.exe", "-i", KEY, "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", f"debian@{ip}", cmd],
        capture_output=True, text=True, timeout=timeout,
    )
    if check and p.returncode != 0:
        raise RuntimeError(f"ssh {ip} failed ({p.returncode}): {p.stderr.strip() or p.stdout.strip()}")
    return p.returncode, p.stdout.strip(), p.stderr.strip()

def start_node(name, ip, fresh=True):
    prep = "sudo systemctl stop doxray-ha-etcd 2>/dev/null || true; sudo systemctl reset-failed doxray-ha-etcd 2>/dev/null || true; sudo rm -rf /tmp/doxray-etcd-ha; " if fresh else "sudo systemctl stop doxray-ha-etcd 2>/dev/null || true; sudo systemctl reset-failed doxray-ha-etcd 2>/dev/null || true; "
    state = "new" if fresh else "existing"
    cmd = (
        f"{prep}mkdir -p /tmp/doxray-etcd-ha && "
        f"sudo systemd-run --unit=doxray-ha-etcd --collect --property=Type=simple "
        f"/usr/bin/etcd --name {name} --data-dir /tmp/doxray-etcd-ha "
        f"--listen-peer-urls http://0.0.0.0:{PPORT} "
        f"--initial-advertise-peer-urls http://{ip}:{PPORT} "
        f"--listen-client-urls http://0.0.0.0:{CPORT} "
        f"--advertise-client-urls http://{ip}:{CPORT} "
        f"--initial-cluster-token doxray-ha-proof-v1 "
        f"--initial-cluster '{INITIAL}' "
        f"--initial-cluster-state {state}"
    )
    ssh(ip, cmd)

def stop_node(ip):
    ssh(ip, "sudo systemctl stop doxray-ha-etcd 2>/dev/null || true; sudo systemctl reset-failed doxray-ha-etcd 2>/dev/null || true", check=False)

def etcdctl(ip, args, endpoints=None, timeout_s=4):
    ep = endpoints or f"http://{ip}:{CPORT}"
    rc, out, err = ssh(
        ip,
        f"ETCDCTL_API=3 etcdctl --endpoints='{ep}' --command-timeout={timeout_s}s {args}",
        timeout=timeout_s + 10, check=False,
    )
    return rc, out, err

def main():
    proof = {"nodes": dict(NODES), "steps": []}
    try:
        print("1. Booting 3-node multi-host etcd Raft cluster across 3 physical VMs...")
        for name, ip in NODES:
            start_node(name, ip, fresh=True)
        # Wait up to 15s for 3/3 healthy
        healthy = False
        for _ in range(15):
            rc, out, _ = etcdctl(NODES[0][1], "endpoint health", endpoints=ENDPOINTS)
            if rc == 0 and out.count("is healthy") == 3:
                healthy = True
                break
            time.sleep(1)
        assert healthy, f"3/3 cluster failed to become healthy: {out}"
        rc, status_out, _ = etcdctl(NODES[0][1], "endpoint status --write-out=table", endpoints=ENDPOINTS)
        rc_w, _, err_w = etcdctl(NODES[0][1], "put doxray/ha/step1 healthy_3of3", endpoints=ENDPOINTS)
        assert rc_w == 0, err_w
        # Read from Node 3 directly to prove cross-host Raft replication
        rc_r, val3, _ = etcdctl(NODES[2][1], "get doxray/ha/step1 --print-value-only")
        assert rc_r == 0 and val3 == "healthy_3of3", f"n3 read={val3}"
        proof["steps"].append({"step": "1_quorum_3of3", "status": "PASS", "replicated_to_n3": val3})
        print(f"  [PASS] 3/3 quorum healthy & replicated across all 3 physical VMs!\n{status_out}")

        print("2. Fault Test 1: Killing Node 3 (148.113.37.132) -> verifying 2/3 quorum continues...")
        stop_node(NODES[2][1])
        time.sleep(2)
        ep_12 = f"http://{NODES[0][1]}:{CPORT},http://{NODES[1][1]}:{CPORT}"
        rc_w2, _, err_w2 = etcdctl(NODES[0][1], "put doxray/ha/after_n3_kill survived_2of3", endpoints=ep_12)
        assert rc_w2 == 0, f"2/3 write failed: {err_w2}"
        rc_r2, val2, _ = etcdctl(NODES[1][1], "get doxray/ha/after_n3_kill --print-value-only")
        assert rc_r2 == 0 and val2 == "survived_2of3"
        proof["steps"].append({"step": "2_failover_1node_kill", "status": "PASS", "n2_read": val2})
        print("  [PASS] 1-node kill survived: 2/3 quorum continued accepting & replicating writes!")

        print("3. Fault Test 2: Killing Node 2 (148.113.59.53) -> verifying minority 1/3 REFUSES writes...")
        stop_node(NODES[1][1])
        time.sleep(2)
        rc_w3, _, err_w3 = etcdctl(NODES[0][1], "put doxray/ha/split_brain must_fail", timeout_s=3)
        assert rc_w3 != 0, "CRITICAL: minority 1/3 node accepted a write!"
        proof["steps"].append({"step": "3_minority_write_refusal", "status": "PASS", "refusal_rc": rc_w3})
        print("  [PASS] Minority 1/3 node cleanly REFUSED write (zero split-brain)!")

        print("4. Recovery Test: Restarting Nodes 2 & 3 -> verifying Raft catch-up & 3/3 repair...")
        start_node("n2", NODES[1][1], fresh=False)
        start_node("n3", NODES[2][1], fresh=False)
        recovered = False
        for _ in range(15):
            rc, out, _ = etcdctl(NODES[0][1], "endpoint health", endpoints=ENDPOINTS)
            if rc == 0 and out.count("is healthy") == 3:
                recovered = True
                break
            time.sleep(1)
        assert recovered, f"cluster failed to recover 3/3: {out}"
        # Verify Node 3 caught up the write that happened while it was dead!
        rc_c, caught_up, _ = etcdctl(NODES[2][1], "get doxray/ha/after_n3_kill --print-value-only")
        assert rc_c == 0 and caught_up == "survived_2of3", f"n3 catchup={caught_up}"
        rc_w4, _, _ = etcdctl(NODES[0][1], "put doxray/ha/after_rejoin repaired_3of3", endpoints=ENDPOINTS)
        assert rc_w4 == 0
        rc_r4, val_final, _ = etcdctl(NODES[2][1], "get doxray/ha/after_rejoin --print-value-only")
        assert rc_r4 == 0 and val_final == "repaired_3of3"
        proof["steps"].append({"step": "4_rejoin_and_repair", "status": "PASS", "n3_caught_up": caught_up, "final_val": val_final})
        print("  [PASS] Nodes 2 & 3 rejoined, caught up missed Raft entries, and restored 3/3 quorum!")

        proof["overall"] = "PASS"
        out_path = pathlib.Path(r"C:\Users\payme\.gemini\antigravity\brain\b225e213-10e0-4daa-924a-20761553ed6d\scratch\phase2-3node-ha-proof.json")
        out_path.write_text(json.dumps(proof, indent=2))
        print("\n=== REAL 3-NODE MULTI-HOST HA QUORUM PROOF: 4/4 PASSED ===")
    finally:
        for _, ip in NODES:
            stop_node(ip)

if __name__ == "__main__":
    main()

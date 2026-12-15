# Synthetic runbook

When the disk on a worker node is full, the scheduler stops placing new jobs
there. Rotate the oldest log archives first, then restart the log shipper.

If the cache warm-up takes longer than five minutes, check the cache
replication lag before restarting anything.

Never delete the evidence archive by hand. Restore single ranges instead and
verify each range against its recorded checksum.

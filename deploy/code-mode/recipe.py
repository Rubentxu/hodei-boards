# Bounded synthetic receipt recipe (HDB-282 / KUBE-27).
# Runs inside the sandbox prelude (tasks/public_task/emit helpers);
# it is never executed by the host Python interpreter. With the
# synthetic input in this directory it must emit exactly:
#   {"count":2,"ids":["SYN-2","SYN-3"]}
ready = [public_task(t) for t in tasks() if t['readiness']['isReady']]
emit({'count': len(ready), 'ids': [t['id'] for t in ready]})

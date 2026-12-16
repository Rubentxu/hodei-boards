// Holds a proper-lockfile lock (the oracle's lock implementation) for the
// AC6 lock-interoperability characterization until a release sentinel appears.
const fs = require("fs");
const path = require("path");
const lockfile = require(process.argv[2]);
const target = process.argv[3];
const lockPath = process.argv[4];
const releaseFile = process.argv[5];

fs.mkdirSync(path.dirname(lockPath), { recursive: true });
lockfile
  .lock(target, { lockfilePath: lockPath, realpath: true, stale: 10000 })
  .then(async (release) => {
    process.stdout.write("LOCKED\n");
    const timer = setInterval(async () => {
      if (fs.existsSync(releaseFile)) {
        clearInterval(timer);
        await release();
        process.stdout.write("RELEASED\n");
        process.exit(0);
      }
    }, 50);
  })
  .catch((error) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exit(1);
  });

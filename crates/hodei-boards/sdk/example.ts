// Compiled example journey (HDB-90 / DIST-API2, criterion 1):
// discover the project destination, negotiate the catalog
// version, reserve the next work and obtain its context capsule.
// Selection, claiming and capsule rules all run on the server;
// this file only sequences the typed calls.
//
// Usage:
//   node dist/example.js [projectRoot]
//   node dist/example.js --check-destination <dir>
//
// The binary resolves from HODEI_BOARDS_BIN (default:
// "hodei-boards" on PATH). Exit codes: 0 journey completed or
// destination unique; 3 typed BoardsError in --check-destination
// mode; 1 typed BoardsError during the journey.

import { BoardsClient, BoardsError, CliTransport } from "./client.js";
import { CAPABILITIES, CATALOG_SCHEMA_VERSION } from "./generated/boards.js";

function clientFor(projectRoot: string): BoardsClient {
  const binary = process.env.HODEI_BOARDS_BIN ?? "hodei-boards";
  return new BoardsClient(new CliTransport(binary), projectRoot);
}

function printError(error: BoardsError): void {
  console.log(`CODE=${error.code}`);
  if (error.candidates.length > 0) {
    console.log(`CANDIDATES=${error.candidates.join(",")}`);
  }
  console.log(`MESSAGE=${error.message}`);
}

function checkDestination(dir: string): number {
  const client = clientFor(dir);
  try {
    const explanation = client.explainDestination(dir);
    console.log(`DESTINATION=${explanation.selectedRoot ?? ""}`);
    console.log("AMBIGUOUS=false");
    return 0;
  } catch (error) {
    if (error instanceof BoardsError) {
      printError(error);
      return 3;
    }
    throw error;
  }
}

function journey(projectRoot: string): number {
  const client = clientFor(projectRoot);
  try {
    const destination = client.requireUniqueDestination(projectRoot);
    console.log(`DESTINATION=${destination.selectedRoot ?? ""}`);

    const discovery = client.discover({ version: CATALOG_SCHEMA_VERSION });
    console.log(`CATALOG_VERSION=${discovery.catalogVersion}`);
    console.log(`CAPABILITIES=${discovery.count}`);
    const syncCatalogued = CAPABILITIES.some((entry) => entry.id === "sync.run");
    console.log(`SYNC_CATALOGUED=${syncCatalogued ? "true" : "false"}`);

    const preview = client.nextPreview();
    console.log(`NEXT_PREVIEW=${preview.selected?.taskId ?? "none"}`);

    const claim = client.nextClaim("sdk-example");
    console.log(`OUTCOME=${claim.outcome}`);
    if (!claim.reserved || claim.candidate === undefined) {
      console.log("RESERVED=none");
      return 0;
    }
    const taskId = claim.candidate.taskId;
    console.log(`RESERVED=${taskId}`);

    const capsule = client.contextCapsule(taskId);
    console.log(`CONTEXT_TASK=${capsule.identity?.taskId ?? taskId}`);
    console.log(`CONTEXT_CAPSULE=${capsule.capsuleId ?? "unknown"}`);
    return 0;
  } catch (error) {
    if (error instanceof BoardsError) {
      printError(error);
      return 1;
    }
    throw error;
  }
}

const flag = process.argv[2];
if (flag === "--check-destination") {
  const dir = process.argv[3] ?? process.cwd();
  process.exit(checkDestination(dir));
} else {
  process.exit(journey(flag ?? process.cwd()));
}

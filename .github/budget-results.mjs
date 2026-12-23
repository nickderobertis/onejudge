// Holds .github/budget-results.yaml to the tree: every budgets file and budget is
// listed, every measured one saves its report and has it uploaded even after a
// failure, and the collect-only budget-results job reads those uploads on every
// pull request and on every push to main, with no required check waiting on it.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { basename, join } from "node:path";
import YAML from "yaml";
import { truthy } from "@actions/expressions/result";
import { expression, render } from "./workflow-graph.mjs";

export const COLLECTOR = {
  job: "budget-results",
  action: "nickderobertis/onebudgetspec-github-action@",
  permissions: { contents: "read", actions: "read", "pull-requests": "write" },
  pullRequestWorkflow: "ci.yml",
  pushWorkflow: "budget-history.yml",
  base: "main",
};
// The directories onebudgetspec-github-action never reads production budgets from.
const FIXTURE_DIRS = [
  "fixture",
  "fixtures",
  "__fixtures__",
  "testdata",
  "conformance",
];
const REQUIRED_CONTEXTS_SOURCE = "crates/onejudge-repo/tests/workflows.rs";

const unignored = (root) =>
  execFileSync(
    "git",
    ["ls-files", "-z", "--cached", "--others", "--exclude-standard"],
    { cwd: root, encoding: "utf8" },
  )
    .split("\0")
    .filter(Boolean);

// Everything the audit reads, as plain data, so a test can plant a break in a copy.
export function loadBudgetWiring(root) {
  const files = unignored(root);
  const read = (path) => readFileSync(join(root, path), "utf8");
  const budgetsFiles = Object.fromEntries(
    files
      .filter((path) => /^budgets\.ya?ml$/.test(basename(path)))
      .filter((path) => !path.split("/").some((d) => FIXTURE_DIRS.includes(d)))
      .map((path) => [path, YAML.parse(read(path))]),
  );
  const projects = Object.fromEntries(
    files
      .filter((path) => basename(path) === "project.json")
      .map((path) => JSON.parse(read(path)))
      .map((project) => [project.name, project]),
  );
  const sources = {};
  for (const project of Object.values(projects))
    for (const target of Object.values(project.targets || {})) {
      const [program, script] = argv(target.command);
      if (program === "node" && script && files.includes(script))
        sources[script] = read(script);
    }
  const workflowDir = ".github/workflows/";
  const workflows = Object.fromEntries(
    files
      .filter((p) => p.startsWith(workflowDir) && /\.ya?ml$/.test(p))
      .map((p) => [p.slice(workflowDir.length), YAML.parse(read(p))]),
  );
  const required = read(REQUIRED_CONTEXTS_SOURCE).match(
    /const REQUIRED_CONTEXTS: &\[&str\] = &\[([\s\S]*?)\];/,
  );
  if (!required)
    throw new Error(`no REQUIRED_CONTEXTS list in ${REQUIRED_CONTEXTS_SOURCE}`);
  return {
    list: YAML.parse(read(".github/budget-results.yaml")),
    budgetsFiles,
    projects,
    nx: JSON.parse(read("nx.json")),
    sources,
    justfile: read("justfile"),
    workflows,
    requiredContexts: [...required[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]),
  };
}

function argv(command) {
  return typeof command === "string" ? command.trim().split(/\s+/) : [];
}
// GitHub adds an implicit `success()` to a job condition naming no status function.
const jobCondition = (condition = "") =>
  /\b(always|success|failure|cancelled)\(\)/.test(condition)
    ? condition
    : `success() && (${condition.replace(/^\s*\$\{\{([\s\S]*)\}\}\s*$/, "$1") || "true"})`;
const always = (condition) =>
  typeof condition === "string" &&
  condition.replace(/^\s*\$\{\{([\s\S]*)\}\}\s*$/, "$1").trim() === "always()";
function recipe(justfile, name) {
  const lines = justfile.split("\n");
  const start = lines.findIndex((l) => new RegExp(`^${name}[ :]`).test(l));
  if (start < 0) return "";
  const body = [];
  for (const line of lines.slice(start + 1)) {
    if (line && !/^\s/.test(line)) break;
    body.push(line);
  }
  return body.join("\n");
}
// A glob of `*` wildcards, as `saved-results-artifacts` takes one.
const matches = (pattern, name) =>
  new RegExp(
    `^${pattern
      .split("*")
      .map((s) => s.replace(/[.+?^${}()|[\]\\]/g, "\\$&"))
      .join(".*")}$`,
  ).test(name);

function measuredProblems(repo, file, entry) {
  const problems = [];
  const at = `${file}`;
  for (const key of [
    "target",
    "report",
    "workflow",
    "job",
    "step",
    "artifact",
  ])
    if (typeof entry[key] !== "string" || !entry[key])
      problems.push(`${at}: names no ${key}`);
  if (problems.length) return problems;
  const [projectName, targetName] = entry.target.split(":");
  const target = repo.projects[projectName]?.targets?.[targetName];
  if (!target) return [`${at}: Nx target ${entry.target} does not exist`];
  const args = argv(target.command);
  const saveAt = args.indexOf("--save-results");
  if (saveAt < 0 || args[saveAt + 1] !== entry.report)
    problems.push(
      `${at}: ${entry.target} no longer saves its report: its command must pass --save-results ${entry.report}`,
    );
  if (args[0] === "node") {
    const source = repo.sources[args[1]] ?? "";
    if (!source.includes('"--save-results"') || !source.includes("saveResults"))
      problems.push(
        `${at}: ${args[1]} no longer saves its report: it must hand --save-results to the SDK's saveResults`,
      );
  }
  const cached =
    target.cache ?? repo.nx.targetDefaults?.[targetName]?.cache ?? false;
  const outputs = (target.outputs || []).map((o) =>
    o.replace(/^\{workspaceRoot\}\//, "").replace(/\/$/, ""),
  );
  if (
    cached &&
    !outputs.some((o) => o === entry.report || entry.report.startsWith(`${o}/`))
  )
    problems.push(
      `${at}: Nx caches ${entry.target} but its outputs do not name ${entry.report}, so a cached run would not restore the report`,
    );

  const job = repo.workflows[entry.workflow]?.jobs?.[entry.job];
  if (!job) return [...problems, `${at}: no job ${entry.workflow}:${entry.job}`];
  const steps = job.steps || [];
  const measuring = steps.findIndex(
    (s) => typeof s.run === "string" && s.run.includes(entry.step),
  );
  if (measuring < 0) {
    problems.push(`${at}: no step of ${entry.job} runs \`${entry.step}\``);
  } else {
    const run = steps[measuring].run;
    const viaRecipe = run.match(/\bjust ([\w-]+)/);
    const reaches =
      run.includes(`nx run ${entry.target}`) ||
      (viaRecipe &&
        recipe(repo.justfile, viaRecipe[1]).includes(`nx run ${entry.target}`));
    if (!reaches)
      problems.push(
        `${at}: \`${entry.step}\` in ${entry.job} does not run ${entry.target}`,
      );
  }
  const uploads = steps
    .map((step, index) => ({ step, index }))
    .filter(
      ({ step }) =>
        String(step.uses || "").startsWith("actions/upload-artifact@") &&
        step.with?.name === entry.artifact,
    );
  const upload = uploads.find(({ step }) => {
    const path = String(step.with?.path || "").replace(/\/$/, "");
    return entry.report === path || entry.report.startsWith(`${path}/`);
  });
  if (!upload)
    problems.push(
      `${at}: ${entry.job} has no upload of ${entry.report} as ${entry.artifact}`,
    );
  else {
    if (!always(upload.step.if))
      problems.push(
        `${at}: the upload of ${entry.artifact} is skipped after a failure: it must run \`if: always()\``,
      );
    if (upload.index < measuring)
      problems.push(
        `${at}: ${entry.artifact} is uploaded before \`${entry.step}\` saves it`,
      );
  }
  return problems;
}

function collectorJobProblems(repo, workflow, artifacts) {
  const problems = [];
  const job = repo.workflows[workflow]?.jobs?.[COLLECTOR.job];
  const at = `${workflow}:${COLLECTOR.job}`;
  if (!job) return [`${at} does not exist`];
  const permissions = job.permissions || {};
  if (
    JSON.stringify(Object.entries(permissions).sort()) !==
    JSON.stringify(Object.entries(COLLECTOR.permissions).sort())
  )
    problems.push(
      `${at}: its permissions must be exactly ${JSON.stringify(COLLECTOR.permissions)}, not ${JSON.stringify(permissions)}`,
    );
  const steps = job.steps || [];
  if (steps.some((s) => s.run !== undefined))
    problems.push(`${at}: it is collect-only, so no step may run a command`);
  const action = steps.filter((s) =>
    String(s.uses || "").startsWith(COLLECTOR.action),
  );
  if (action.length !== 1)
    problems.push(`${at}: it must use ${COLLECTOR.action} exactly once`);
  for (const step of action) {
    if (String(step.with?.["collect-only"]) !== "true")
      problems.push(`${at}: it must set collect-only: true`);
    const pattern = step.with?.["saved-results-artifacts"];
    for (const name of artifacts)
      if (typeof pattern !== "string" || !matches(pattern, name))
        problems.push(
          `${at}: saved-results-artifacts ${JSON.stringify(pattern)} does not read ${name}`,
        );
  }
  return problems;
}

// Each concurrency group must differ between two pushes, and never cancel.
function perPushProblems(at, concurrency) {
  if (!concurrency || typeof concurrency.group !== "string")
    return [`${at}: it needs a concurrency group per pushed commit`];
  const groupFor = (sha) =>
    render(concurrency.group, {
      github: {
        sha,
        ref: "refs/heads/main",
        workflow: "budget-history",
        event_name: "push",
        event: {},
      },
    });
  const problems = [];
  if (groupFor("a".repeat(40)) === groupFor("b".repeat(40)))
    problems.push(
      `${at}: two pushes share the concurrency group ${JSON.stringify(concurrency.group)}, so one cancels or replaces the other`,
    );
  if (concurrency["cancel-in-progress"] !== false)
    problems.push(`${at}: its concurrency must set cancel-in-progress: false`);
  return problems;
}

export function budgetWiringProblems(repo) {
  const problems = [];
  const listed = repo.list?.files || {};
  for (const [file, doc] of Object.entries(repo.budgetsFiles)) {
    const entry = listed[file];
    if (!entry) {
      problems.push(`budgets file ${file} is missing from the list`);
      continue;
    }
    const ids = (doc?.budgets || []).map((b) => b.id);
    const named = entry.budgets || [];
    for (const id of ids)
      if (!named.includes(id))
        problems.push(`${file}: budget ${id} is missing from the list`);
    for (const id of named)
      if (!ids.includes(id))
        problems.push(`${file}: the list names ${id}, which it does not hold`);
  }
  for (const file of Object.keys(listed))
    if (!(file in repo.budgetsFiles))
      problems.push(`the list names ${file}, which is no budgets file here`);

  const artifacts = new Set();
  const uploaders = new Set();
  for (const [file, entry] of Object.entries(listed)) {
    if (typeof entry.not_measured === "string") {
      if (!entry.not_measured.trim() || entry.target)
        problems.push(
          `${file}: not_measured takes a reason and no measuring command`,
        );
      continue;
    }
    if (entry.not_measured !== undefined)
      problems.push(`${file}: not_measured must be the reason, as text`);
    problems.push(...measuredProblems(repo, file, entry));
    if (entry.workflow !== COLLECTOR.pullRequestWorkflow)
      problems.push(
        `${file}: it is uploaded in ${entry.workflow}, which ${COLLECTOR.job} does not run after`,
      );
    artifacts.add(entry.artifact);
    uploaders.add(entry.job);
  }

  // On every pull request, after every uploading job, whatever each ended with.
  const pr = repo.workflows[COLLECTOR.pullRequestWorkflow];
  problems.push(
    ...collectorJobProblems(repo, COLLECTOR.pullRequestWorkflow, artifacts),
  );
  const prJob = pr?.jobs?.[COLLECTOR.job];
  if (prJob) {
    const prOn = pr.on?.pull_request;
    if (pr.on?.pull_request === undefined)
      problems.push(`${COLLECTOR.pullRequestWorkflow} must run on pull_request`);
    else if (
      prOn &&
      ["paths", "paths-ignore", "branches", "branches-ignore"].some(
        (k) => k in prOn,
      )
    )
      problems.push(
        `${COLLECTOR.pullRequestWorkflow}: a pull_request filter would skip ${COLLECTOR.job} on some pull requests`,
      );
    const needs = [prJob.needs || []].flat();
    for (const job of uploaders)
      if (!needs.includes(job))
        problems.push(`${COLLECTOR.job} must run after ${job}, which uploads`);
    for (const result of ["success", "failure", "cancelled", "skipped"]) {
      const context = {
        github: { event_name: "pull_request" },
        needs: Object.fromEntries(needs.map((n) => [n, { result }])),
      };
      if (!truthy(expression(jobCondition(prJob.if), context)))
        problems.push(
          `${COLLECTOR.job} is skipped on a pull request whose ${needs.join(", ")} ended ${result}`,
        );
    }
    if (prJob.concurrency?.["cancel-in-progress"] !== false)
      problems.push(
        `${COLLECTOR.pullRequestWorkflow}:${COLLECTOR.job}: one comment writer per pull request needs cancel-in-progress: false`,
      );
  }

  // On every push to main, alone, in a run no later push cancels or replaces.
  const push = repo.workflows[COLLECTOR.pushWorkflow];
  if (!push) problems.push(`${COLLECTOR.pushWorkflow} does not exist`);
  else {
    const on = push.on || {};
    if (
      JSON.stringify(Object.keys(on)) !== '["push"]' ||
      JSON.stringify(on.push) !== JSON.stringify({ branches: [COLLECTOR.base] })
    )
      problems.push(
        `${COLLECTOR.pushWorkflow} must run on every push to ${COLLECTOR.base} and nothing else`,
      );
    if (JSON.stringify(Object.keys(push.jobs || {})) !== `["${COLLECTOR.job}"]`)
      problems.push(`${COLLECTOR.pushWorkflow} must hold ${COLLECTOR.job} alone`);
    problems.push(
      ...collectorJobProblems(repo, COLLECTOR.pushWorkflow, artifacts),
    );
    const job = push.jobs?.[COLLECTOR.job];
    if (job?.needs !== undefined || job?.if !== undefined)
      problems.push(
        `${COLLECTOR.pushWorkflow}:${COLLECTOR.job} must neither wait on nor be gated by anything`,
      );
    problems.push(
      ...perPushProblems(`${COLLECTOR.pushWorkflow}`, push.concurrency),
      ...perPushProblems(
        `${COLLECTOR.pushWorkflow}:${COLLECTOR.job}`,
        job?.concurrency,
      ),
    );
  }

  // No required check waits for it.
  for (const [name, doc] of Object.entries(repo.workflows))
    for (const [id, job] of Object.entries(doc?.jobs || {})) {
      if ([job.needs || []].flat().includes(COLLECTOR.job))
        problems.push(`${name}:${id} waits for ${COLLECTOR.job}`);
      if (
        id === COLLECTOR.job &&
        (repo.requiredContexts.includes(id) ||
          repo.requiredContexts.includes(job.name))
      )
        problems.push(`${name}:${id} is a required check`);
    }
  return problems;
}

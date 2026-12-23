import { check } from "@onebudgetspec/sdk";
import { commandOptions } from "./command-options.mjs";
// The report is saved whatever the verdict, so CI's budget-results job collects
// a failed check's figures too (.github/budget-results.yaml).
const options = commandOptions(process.argv.slice(2), ["--save-results"]);
const result = await check({
  paths: [".github/budgets.yaml"],
  saveResults: options["--save-results"],
});
console.log(
  JSON.stringify(
    result.results.map(({ id, actual, verdict, error }) => ({
      id,
      actual,
      verdict,
      error,
    })),
  ),
);
for (const row of result.results) {
  if (row.verdict !== "within")
    console.error(`${row.id}: ${row.error || row.verdict}`);
}
if (result.results.some((r) => r.verdict !== "within")) process.exit(1);

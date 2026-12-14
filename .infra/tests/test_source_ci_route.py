import os
import pathlib
import subprocess
import tomllib
import unittest


ROOT = pathlib.Path(__file__).resolve().parents[2]


class SourceCiRouteTests(unittest.TestCase):
    def test_ordinary_tasks_exclude_archive_and_retired_project_hook(self):
        with (ROOT / ".infra/ci/ci.toml").open("rb") as config_file:
            config = tomllib.load(config_file)
        tasks = config["tasks"]

        self.assertNotIn("package", tasks)
        self.assertNotIn("project-hook", tasks)
        self.assertIn("verify", tasks)
        for task in [
            "style",
            "clippy",
            "strict-doc",
            "readme",
            "feature-matrix",
            "fuzz",
            "coverage",
            "audit",
        ]:
            self.assertIn(task, tasks)
        self.assertNotIn("hook", config.get("local", {}))
        self.assertIs(config["local"]["verify_package"], False)

    def test_verify_route_uses_standard_infrastructure_entry_without_project_hook(self):
        check = (ROOT / ".infra/bin/ci-check.sh").read_text()
        bootstrap = (ROOT / ".infra/bootstrap.sh").read_text()
        self.assertIn('.infra/bin/ci-check.sh "$@"', check)
        self.assertIn('"verify"', (ROOT / ".infra/ci/ci.toml").read_text())
        self.assertIn('run_latest rs-infra-ci --project "$project_root" "$@" check', bootstrap)
        self.assertNotIn("project-ci-check", bootstrap)
        self.assertNotIn("project-hook", bootstrap)
        self.assertNotIn('run --suite package', bootstrap)

    def test_verify_plan_excludes_package_suite(self):
        self.assertTrue(os.environ.get("RS_INFRA_SHARED_ROOT"), "RS_INFRA_SHARED_ROOT is required")
        self.assertTrue(os.environ.get("RS_INFRA_TOOLS_BIN"), "RS_INFRA_TOOLS_BIN is required")
        result = subprocess.run(
            [
                str(ROOT / ".infra/bin/infra-tool.sh"),
                "rs-infra-ci",
                "--project",
                str(ROOT),
                "--only=verify",
                "plan",
            ],
            cwd=ROOT,
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        plan = result.stdout
        for step in [
            "lock check",
            "run --suite build",
            "run --suite test",
            "run --suite doc",
        ]:
            with self.subTest(step=step):
                self.assertEqual(plan.count(step), 1, plan)
        self.assertNotIn("run --suite package", plan)

    def test_reviewable_plan_matches_wrapper_and_hosted_route(self):
        plan = (ROOT / ".infra/ci/source-verification-plan.md").read_text()
        for expected in [
            "./.infra/bin/ci-check.sh",
            "./.infra/bin/ci-check.sh --only=verify",
            "standard `verify` route",
            "lock, build, test, and documentation gates",
            "project hook is retired",
            "feature matrix",
            "coverage",
        ]:
            self.assertIn(expected, plan)

    def test_documentation_profiles_select_sources_and_lock_the_resolved_graph(self):
        harness = (ROOT / "tests/documentation_examples_tests.rs").read_text()
        selection = harness.split("fn test_readme_and_user_guide_examples_compile()", 1)[1]
        self.assertIn('candidate_source_root("QUBIT_IO_CANDIDATE_MANIFEST")', selection)
        self.assertIn('candidate_source_root("QUBIT_SPI_CANDIDATE_MANIFEST")', selection)
        self.assertIn('args(["metadata", "--format-version", "1"])', selection)
        self.assertIn('args(["metadata", "--locked", "--format-version", "1"])', selection)
        self.assertIn("validate_candidate_lock_graph(", selection)
        self.assertIn("&normalized_graph", selection)
        self.assertNotIn("pin_profile_package", selection)
        self.assertNotIn("--precise", selection)
        self.assertIn("copy_candidate_lockfile(root, workspace.path(), &parsed_manifest)", selection)
        self.assertNotIn('env("CARGO_TARGET_DIR"', selection)
        self.assertIn("validate_candidate_local_files_edge(&graph", selection)
        self.assertIn("candidate_sha(&path)", selection)
        self.assertIn("identities=[{identities}]", selection)
        source_selection = selection.split("let mut candidate_sources", 1)[1].split("let workspace", 1)[0]
        self.assertNotIn("is_file()", source_selection)
        self.assertIn('"qubit-fs-registry"', source_selection)
        self.assertIn('"qubit-local-files"', source_selection)

    def test_hosted_workflow_keeps_shared_runner_and_windows_suite(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertIn("source-route-contract:", workflow)
        self.assertIn("uses: qubit-ltd/rs-infra-ci/.github/workflows/github-ci.yml@d0e5669fc6608c5daa159b1ca3d62f1f4e5f9566", workflow)
        self.assertIn("./.infra/bin/ci-check.sh --only=verify", (ROOT / ".infra/ci/source-verification-plan.md").read_text())
        self.assertIn("cargo test --locked --no-default-features --features registry --lib --tests", workflow)
        self.assertNotIn("run --suite package", workflow)
        release = (ROOT / ".github/workflows/package-archive.yml").read_text()
        self.assertIn("workflow_dispatch:", release)
        self.assertIn("run --suite package", release)


if __name__ == "__main__":
    unittest.main()

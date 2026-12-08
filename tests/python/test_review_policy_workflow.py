import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


class ReviewPolicyWorkflowTests(unittest.TestCase):
    def test_ready_pr_transitions_and_review_events_are_covered(self):
        workflow = (ROOT / "tests/fixtures/retired-github-workflows/review-policy.yml").read_text()
        self.assertIn("types: [opened, reopened, ready_for_review, synchronize]", workflow)
        self.assertIn("types: [submitted, dismissed]", workflow)
        self.assertIn("name: Review Policy / Gate", workflow)
        self.assertIn("if: github.event.pull_request.draft != true", workflow)
        self.assertIn(
            "group: review-policy-${{ github.event_name }}-${{ github.event.pull_request.number }}",
            workflow,
        )

import type { BadgeTone } from "@/ui/badge";

import type { TrackerIntake } from "./queries";

const BEFORE_APPROVAL = [
  "accepted",
  "drafting",
  "awaiting_approval",
  "failed",
] as const;

export const MAX_RETRIES = 3;

export function stateTone(state: string): BadgeTone {
  switch (state) {
    case "failed":
      return "danger";
    case "awaiting_decision":
    case "awaiting_approval":
      return "attention";
    case "approved":
    case "in_progress":
    case "in_review":
      return "progress";
    case "done":
      return "success";
    default:
      return "neutral";
  }
}

export function canDismiss(intake: TrackerIntake): boolean {
  if (intake.state === "awaiting_decision") {
    return (
      intake.spec == null ||
      (intake.spec.state !== "approved" && intake.spec.state !== "shipped")
    );
  }
  return (BEFORE_APPROVAL as readonly string[]).includes(intake.state);
}

export function canRetry(intake: TrackerIntake): boolean {
  return intake.state === "failed" && intake.retries < MAX_RETRIES;
}

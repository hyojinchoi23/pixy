# QuestionCard

Questions from the agent that wait for your answer, docked above the Composer.

**Source:** Pixy's own, laid out after Sphere's QuestionCard. shadcn has no question block, so it composes shadcn Button with a plain option list. Shares its frame with PermissionCard (`RequestCard`).

**Provide:** `<QuestionCard questions agent onAnswer onDecline>`; each question is `{ question, options?: [{ label, description?, recommended? }], multiple? }` (the shape of yamu's `tools.ask`). `answerAction` / `declineAction` are aliases for hosts that only pass non-`on*` props.

- **Place:** docked right above the Composer, never in the scrolling transcript. While it is open the session's sidebar dot is `needs` amber.
- **Frame:** square, `border-strong` frame, `elevation-2` (`shadow-md`), 18px padding, 16px between parts.
- **Header:** a 6px `needs` square, "Pixy asks" in mono 15px semibold, and the position (`1/2`) on the right when there is more than one question. One question at a time.
- **Lead:** the question in 14px; a multiple-choice question adds "Choose one or more" under it in 12px `muted-foreground`.
- **Options:** rows with 10px padding and 4px between them. A 20px square marker holds the keyboard number (1–9, mono); the picked marker turns `foreground` with a check and the row fills `accent`. Single and multiple choice use the same marker. Optional description in 12px `muted-foreground`. The recommended option carries "Recommended" in 12px `success` on `success-bg`, and starts picked.
- **Write your own:** the last row is a free-text answer with a pencil icon; typing clears a single-choice pick.
- **Footer:** "Don't answer" as a text button on the left (declines all questions); on the right "Back" (`secondary`, from the second question) and "Next", or "Send answers" on the last question (`primary`, enabled once every question is answered). No keyboard hint text: the numbers on the markers say it.
- Once answered, the card goes away and the turn keeps a folded "Answered N questions ›" step.

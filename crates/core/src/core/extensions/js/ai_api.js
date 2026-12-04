import { Type } from "typebox";

export { Type };

export const StringEnum = (values, options) => ({ ...options, type: "string", enum: [...values] });

export class EventStream {
  #queue = [];
  #waiting = [];
  #done = false;
  #resolveResult;
  #result = new Promise((resolve) => {
    this.#resolveResult = resolve;
  });
  #isComplete;
  #extractResult;

  constructor(isComplete, extractResult) {
    this.#isComplete = isComplete;
    this.#extractResult = extractResult;
  }

  get done() {
    return this.#done;
  }

  push(event) {
    if (this.#done) return;
    if (this.#isComplete(event)) {
      this.#done = true;
      this.#resolveResult(this.#extractResult(event));
    }
    const waiter = this.#waiting.shift();
    if (waiter) waiter({ value: event, done: false });
    else this.#queue.push(event);
  }

  end(result) {
    this.#done = true;
    if (result !== undefined) this.#resolveResult(result);
    while (this.#waiting.length > 0) this.#waiting.shift()({ value: undefined, done: true });
  }

  async *[Symbol.asyncIterator]() {
    while (true) {
      if (this.#queue.length > 0) {
        yield this.#queue.shift();
      } else if (this.#done) {
        return;
      } else {
        const result = await new Promise((resolve) => this.#waiting.push(resolve));
        if (result.done) return;
        yield result.value;
      }
    }
  }

  result() {
    return this.#result;
  }
}

export class AssistantMessageEventStream extends EventStream {
  constructor() {
    super(
      (event) => event.type === "done" || event.type === "error",
      (event) => {
        if (event.type === "done") return event.message;
        if (event.type === "error") return event.error;
        throw new Error("Unexpected event type for final result");
      },
    );
  }
}

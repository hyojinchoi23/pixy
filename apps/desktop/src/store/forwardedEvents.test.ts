import ts from "typescript"
import { expect, it } from "vitest"
import forwarded from "../../fixtures/forwarded-events.json"
import items from "./items.ts?raw"
import session from "./session.ts?raw"
import transcript from "./transcript.ts?raw"
import wire from "./wire.ts?raw"

function dispatchedTypes(sources: string[], discriminators: string[]): Set<string> {
  const types = new Set<string>()
  for (const source of sources) {
    const file = ts.createSourceFile("reducer.ts", source, ts.ScriptTarget.Latest)
    function record(discriminator: ts.Expression, value: ts.Expression): void {
      if (discriminators.includes(discriminator.getText(file)) && ts.isStringLiteral(value)) types.add(value.text)
    }
    function visit(node: ts.Node): void {
      if (ts.isSwitchStatement(node)) {
        for (const clause of node.caseBlock.clauses) {
          if (ts.isCaseClause(clause)) record(node.expression, clause.expression)
        }
      }
      if (ts.isBinaryExpression(node) &&
          (node.operatorToken.kind === ts.SyntaxKind.EqualsEqualsEqualsToken ||
           node.operatorToken.kind === ts.SyntaxKind.ExclamationEqualsEqualsToken)) {
        record(node.left, node.right)
        record(node.right, node.left)
      }
      ts.forEachChild(node, visit)
    }
    visit(file)
  }
  return types
}

it("covers every host event and assistant update dispatched by the screen reducers", () => {
  const events = dispatchedTypes([items, session, transcript, wire], ["body.type", "item.body.type"])
  events.delete("host.stderr")
  expect([...events].sort()).toEqual(forwarded.events)
  expect([...dispatchedTypes([transcript], ["event.type"])].sort()).toEqual(forwarded.assistantUpdates)
})

it("covers the UI methods accepted by the screen", () => {
  const file = ts.createSourceFile("wire.ts", wire, ts.ScriptTarget.Latest)
  const methods = file.statements.filter(ts.isVariableStatement)
    .flatMap((statement) => [...statement.declarationList.declarations])
    .find(({ name }) => ts.isIdentifier(name) && name.text === "DIALOG_METHODS")?.initializer
  expect(methods && ts.isArrayLiteralExpression(methods) &&
    methods.elements.map((element) => ts.isStringLiteral(element) && element.text).sort()).toEqual(forwarded.uiMethods)
})

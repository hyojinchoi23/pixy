const OPTIONAL = Symbol.for("TypeBox.Optional");
const READONLY = Symbol.for("TypeBox.Readonly");

const mark = (schema, symbol) => ({ ...schema, [symbol]: symbol.description });
const plain = (schema) => {
  const { [OPTIONAL]: _o, [READONLY]: _r, ...rest } = schema;
  return rest;
};

export const Type = {
  Any: (options) => ({ ...options }),
  Unknown: (options) => ({ ...options }),
  String: (options) => ({ ...options, type: "string" }),
  Number: (options) => ({ ...options, type: "number" }),
  Integer: (options) => ({ ...options, type: "integer" }),
  Boolean: (options) => ({ ...options, type: "boolean" }),
  Null: (options) => ({ ...options, type: "null" }),
  Literal: (value, options) => ({ ...options, const: value, type: typeof value }),
  Enum: (values, options) => ({
    ...options,
    anyOf: Object.values(values)
      .filter((value, index, all) => all.indexOf(value) === index)
      .map((value) => ({ const: value, type: typeof value })),
  }),
  Array: (items, options) => ({ ...options, type: "array", items: plain(items) }),
  Tuple: (items, options) => ({
    ...options,
    type: "array",
    items: items.map(plain),
    additionalItems: false,
    minItems: items.length,
    maxItems: items.length,
  }),
  Object: (properties, options) => {
    const required = Object.keys(properties).filter((key) => !(OPTIONAL in properties[key]));
    const schema = {
      ...options,
      type: "object",
      properties: Object.fromEntries(Object.entries(properties).map(([key, value]) => [key, plain(value)])),
    };
    if (required.length > 0) schema.required = required;
    return schema;
  },
  Record: (key, value, options) => ({
    ...options,
    type: "object",
    patternProperties: { [key.pattern ?? "^(.*)$"]: plain(value) },
  }),
  Union: (anyOf, options) => ({ ...options, anyOf: anyOf.map(plain) }),
  Intersect: (allOf, options) => ({ ...options, allOf: allOf.map(plain) }),
  Optional: (schema) => mark(schema, OPTIONAL),
  Readonly: (schema) => mark(schema, READONLY),
  Partial: (schema, options) => {
    const { required: _required, ...rest } = schema;
    return { ...rest, ...options };
  },
  Required: (schema, options) => ({ ...schema, ...options, required: Object.keys(schema.properties ?? {}) }),
  Pick: (schema, keys, options) => ({
    ...schema,
    ...options,
    properties: Object.fromEntries(Object.entries(schema.properties ?? {}).filter(([key]) => keys.includes(key))),
    required: (schema.required ?? []).filter((key) => keys.includes(key)),
  }),
  Omit: (schema, keys, options) => ({
    ...schema,
    ...options,
    properties: Object.fromEntries(Object.entries(schema.properties ?? {}).filter(([key]) => !keys.includes(key))),
    required: (schema.required ?? []).filter((key) => !keys.includes(key)),
  }),
  Unsafe: (schema) => ({ ...schema }),
};

export default Type;

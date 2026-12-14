#!/usr/bin/env node
// Generates ui/src/api/generated/apiClient.ts directly from TypeSpec (contracts/client/main.tsp)
// using @typespec/compiler and @typespec/http — no intermediate OpenAPI file.
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const contractsDir = path.join(root, "contracts");
const specEntry = path.join(contractsDir, "client/main.tsp");
const outPath = path.join(root, "ui/src/api/generated/apiClient.ts");

// Resolve @typespec/compiler and @typespec/http from contracts/node_modules.
const require = createRequire(path.join(contractsDir, "package.json"));
const { compile, NodeHost, resolvePath } = await import(
  require.resolve("@typespec/compiler")
);
const { getAllHttpServices } = await import(require.resolve("@typespec/http"));

const program = await compile(NodeHost, resolvePath(specEntry), { noEmit: true });
const errors = program.diagnostics.filter((d) => d.severity === "error");
if (errors.length > 0) {
  for (const d of errors) console.error(d.message);
  process.exit(1);
}

const [services] = getAllHttpServices(program);
const namedModels = new Map();

function tsType(type, seen = new Set()) {
  if (!type) return "unknown";
  switch (type.kind) {
    case "Scalar":
      return scalarToTs(type);
    case "String":
    case "Number":
    case "Boolean":
      return JSON.stringify(type.value);
    case "Intrinsic":
      if (type.name === "null") return "null";
      if (type.name === "void" || type.name === "never") return "void";
      return "unknown";
    case "Enum":
      return [...type.members.values()]
        .map((m) => JSON.stringify(m.value ?? m.name))
        .join(" | ");
    case "EnumMember":
      return JSON.stringify(type.value ?? type.name);
    case "Union": {
      const variants = [...type.variants.values()].map((v) => tsType(v.type, seen));
      return [...new Set(variants)].join(" | ") || "unknown";
    }
    case "Tuple":
      return `[${type.values.map((v) => tsType(v, seen)).join(", ")}]`;
    case "Model": {
      if (type.indexer && type.properties.size === 0) {
        const key = scalarToTs(type.indexer.key);
        if (type.name === "Array") {
          return `Array<${tsType(type.indexer.value, seen)}>`;
        }
        return `Record<${key === "number" ? "number" : "string"}, ${tsType(type.indexer.value, seen)}>`;
      }
      if (type.name && type.namespace?.name === "Wrq") {
        if (!namedModels.has(type.name) && !seen.has(type.name)) {
          seen.add(type.name);
          namedModels.set(type.name, modelBodyToTs(type, seen));
        }
        return type.name;
      }
      return modelBodyToTs(type, seen);
    }
    default:
      return "unknown";
  }
}

function scalarToTs(scalar) {
  let cur = scalar;
  while (cur) {
    switch (cur.name) {
      case "string":
      case "plainDate":
      case "plainTime":
      case "utcDateTime":
      case "offsetDateTime":
      case "duration":
      case "url":
      case "bytes":
        return "string";
      case "boolean":
        return "boolean";
      case "numeric":
      case "integer":
      case "float":
      case "int8":
      case "int16":
      case "int32":
      case "int64":
      case "uint8":
      case "uint16":
      case "uint32":
      case "uint64":
      case "safeint":
      case "float32":
      case "float64":
        return "number";
    }
    cur = cur.baseScalar;
  }
  return "unknown";
}

function modelBodyToTs(model, seen) {
  const fields = [];
  for (const prop of model.properties.values()) {
    const opt = prop.optional ? "?" : "";
    const key = /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(prop.name)
      ? prop.name
      : JSON.stringify(prop.name);
    fields.push(`${key}${opt}: ${tsType(prop.type, seen)}`);
  }
  if (fields.length === 0) {
    if (model.indexer) {
      return `Record<string, ${tsType(model.indexer.value, seen)}>`;
    }
    return "Record<string, unknown>";
  }
  return `{ ${fields.join("; ")} }`;
}

const opLines = [];
for (const service of services) {
  const ops = [...service.operations].sort((a, b) =>
    a.path.localeCompare(b.path) || a.verb.localeCompare(b.verb),
  );
  for (const op of ops) {
    const verb = op.verb.toUpperCase();
    const fnName = op.operation.name;
    const pathParams = [];
    const queryParams = [];
    for (const p of op.parameters.parameters) {
      if (p.type === "path") pathParams.push(p);
      else if (p.type === "query") queryParams.push(p);
    }
    const bodyParam = op.parameters.body;
    const okResp = op.responses.find(
      (r) => r.statusCodes === 200 || r.statusCodes === 201,
    );
    const bodyType = okResp?.responses?.[0]?.body?.type;
    const retTs = bodyType ? tsType(bodyType) : "unknown";

    const args = [];
    for (const p of pathParams) {
      args.push(`${p.name}: ${tsType(p.param.type)}`);
    }
    if (bodyParam?.type && !bodyParam.property?.optional) {
      args.push(`body: ${tsType(bodyParam.type)}`);
    }
    if (queryParams.length > 0) {
      const qFields = queryParams.map((p) => {
        const opt = p.param.optional ? "?" : "";
        return `${p.name}${opt}: ${tsType(p.param.type)}`;
      });
      args.push(`query?: { ${qFields.join("; ")} }`);
    }
    if (bodyParam?.type && bodyParam.property?.optional) {
      args.push(`body?: ${tsType(bodyParam.type)}`);
    }
    args.push("signal?: AbortSignal");

    const urlTemplate = op.path.replace(
      /\{([^}]+)\}/g,
      (_, name) => `\${encodeURIComponent(String(${name}))}`,
    );
    const urlExpr =
      queryParams.length > 0
        ? `\`${urlTemplate}\${buildQuery(query)}\``
        : `\`${urlTemplate}\``;
    const bodyArg = bodyParam?.type ? "body" : "undefined";

    opLines.push(
      `  ${fnName}: (${args.join(", ")}): Promise<${retTs}> => requestJson<${retTs}>(${JSON.stringify(verb)}, ${urlExpr}, ${bodyArg}, signal),`,
    );
    if (verb === "GET") {
      opLines.push(
        `  ${fnName}Raw: (${args.join(", ")}): Promise<Response> => requestRaw(${JSON.stringify(verb)}, ${urlExpr}, undefined, signal),`,
      );
    }
  }
}

const lines = [
  "// AUTO-GENERATED directly from TypeSpec (contracts/client/main.tsp). Do not edit by hand.",
  "",
];

for (const [name, body] of [...namedModels.entries()].sort(([a], [b]) =>
  a.localeCompare(b),
)) {
  lines.push(`export type ${name} = ${body};`);
}

lines.push("");
lines.push("export class ApiError extends Error {");
lines.push("  constructor(readonly status: number, message: string) {");
lines.push("    super(message);");
lines.push("  }");
lines.push("}");
lines.push("");
lines.push("function buildQuery(params?: Record<string, string | number | boolean | Array<string | number | boolean> | null | undefined>): string {");
lines.push("  if (!params) return \"\";");
lines.push("  const sp = new URLSearchParams();");
lines.push("  for (const [k, v] of Object.entries(params)) {");
lines.push("    if (Array.isArray(v)) {");
lines.push("      for (const item of v) sp.append(k, String(item));");
lines.push("    } else if (v !== undefined && v !== null) {");
lines.push("      sp.set(k, String(v));");
lines.push("    }");
lines.push("  }");
lines.push("  const q = sp.toString();");
lines.push("  return q ? `?${q}` : \"\";");
lines.push("}");
lines.push("");
lines.push("async function requestRaw(method: string, url: string, body?: unknown, signal?: AbortSignal): Promise<Response> {");
lines.push("  const init: RequestInit = { method };");
lines.push("  if (signal !== undefined) init.signal = signal;");
lines.push("  if (body !== undefined) {");
lines.push("    init.headers = { \"content-type\": \"application/json\" };");
lines.push("    init.body = JSON.stringify(body);");
lines.push("  }");
lines.push("  const response = await fetch(url, init);");
lines.push("  if (!response.ok) {");
lines.push("    const text = await response.text().catch(() => \"\");");
lines.push("    let message = `${url}: ${response.status}`;");
lines.push("    try {");
lines.push("      const parsed = JSON.parse(text) as { error?: string };");
lines.push("      if (parsed.error) message = parsed.error;");
lines.push("    } catch { /* non-JSON error body keeps status message */ }");
lines.push("    throw new ApiError(response.status, message);");
lines.push("  }");
lines.push("  return response;");
lines.push("}");
lines.push("");
lines.push("async function requestJson<T>(method: string, url: string, body?: unknown, signal?: AbortSignal): Promise<T> {");
lines.push("  const response = await requestRaw(method, url, body, signal);");
lines.push("  return (await response.json()) as T;");
lines.push("}");
lines.push("");
lines.push("export const generatedApi = {");
lines.push(...opLines);
lines.push("};");
lines.push("");

fs.mkdirSync(path.dirname(outPath), { recursive: true });
fs.writeFileSync(outPath, lines.join("\n"));
console.log(
  `Generated ${path.relative(root, outPath)} directly from TypeSpec (${namedModels.size} models, ${opLines.length} methods)`,
);

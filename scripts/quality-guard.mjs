// Author: Liz
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import ts from "typescript";

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const sourceRoot = path.join(projectRoot, "src");
const configPath = path.join(projectRoot, "tsconfig.json");
const configFile = ts.readConfigFile(configPath, ts.sys.readFile);

if (configFile.error) {
  throw new Error(ts.flattenDiagnosticMessageText(configFile.error.messageText, "\n"));
}

const parsedConfig = ts.parseJsonConfigFileContent(configFile.config, ts.sys, projectRoot);
const program = ts.createProgram(parsedConfig.fileNames, parsedConfig.options);
const checker = program.getTypeChecker();
const sourceFiles = program.getSourceFiles().filter(isProjectSourceFile);
const violations = [];
const commandOwners = new Map();
const symbolReferences = new Map();

const BANNED_XTERM_WEBGL = "@xterm/addon-webgl";
const REQUIRED_ICO_FRAMES = [16, 32, 48, 256];
const IGNORED_E2E_DIRS = new Set([
  "node_modules",
  ".git",
  "dist",
  "src-tauri",
  ".vite",
  "coverage",
  ".codex-run",
  "runs",
  "output",
]);

for (const sourceFile of sourceFiles) {
  const relativeFile = relativeProjectPath(sourceFile.fileName);
  inspectImports(sourceFile, relativeFile);
  inspectNodes(sourceFile, relativeFile);
}

inspectDuplicateCommandOwnership();
inspectUnusedExports();
inspectE2ESpecFiles();
inspectWindowsIcon();

if (violations.length > 0) {
  console.error("质量门禁未通过：");
  for (const violation of violations.sort()) console.error(`- ${violation}`);
  process.exitCode = 1;
} else {
  console.log("质量门禁通过：IPC 入口、模块边界、命令所有权、导出引用、前端静态约束与图标帧均符合约定。");
}

function isProjectSourceFile(sourceFile) {
  const normalized = path.resolve(sourceFile.fileName);
  return normalized.startsWith(`${sourceRoot}${path.sep}`) && !sourceFile.isDeclarationFile;
}

function relativeProjectPath(fileName) {
  return path.relative(projectRoot, fileName).replaceAll("\\", "/");
}

function isTestFile(fileName) {
  return /\.(?:test|spec)\.[cm]?[jt]sx?$/.test(fileName);
}

function isBannedWebglSpecifier(specifier) {
  return specifier === BANNED_XTERM_WEBGL || specifier.startsWith(`${BANNED_XTERM_WEBGL}/`);
}

function formatLineLocation(sourceFile, node, relativeFile) {
  const { line } = sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile));
  return `${relativeFile}:${line + 1}`;
}

function inspectImports(sourceFile, relativeFile) {
  for (const statement of sourceFile.statements) {
    const isImportOrExport =
      (ts.isImportDeclaration(statement) || ts.isExportDeclaration(statement)) &&
      statement.moduleSpecifier &&
      ts.isStringLiteral(statement.moduleSpecifier);
    if (!isImportOrExport) continue;
    const specifier = statement.moduleSpecifier.text;
    if (isBannedWebglSpecifier(specifier)) {
      violations.push(`${formatLineLocation(sourceFile, statement, relativeFile)} 禁止导入 ${BANNED_XTERM_WEBGL}`);
    }
    if (!ts.isImportDeclaration(statement)) continue;
    if (
      (specifier === "@tauri-apps/api/core" || specifier === "@tauri-apps/api/event") &&
      relativeFile !== "src/lib/tauriClient.ts"
    ) {
      violations.push(`${relativeFile} 绕过 src/lib/tauriClient.ts 直接导入 ${specifier}`);
    }

    const importedFile = resolveRelativeSourceFile(sourceFile.fileName, specifier);
    if (!importedFile) continue;
    const importedRelative = relativeProjectPath(importedFile);
    if (
      (relativeFile.startsWith("src/lib/") || relativeFile.startsWith("src/components/")) &&
      (importedRelative.startsWith("src/app/") || importedRelative.startsWith("src/features/"))
    ) {
      violations.push(`${relativeFile} 的基础层依赖了上层模块 ${importedRelative}`);
    }
    if (relativeFile.startsWith("src/features/") && importedRelative.startsWith("src/app/")) {
      violations.push(`${relativeFile} 的 feature 层反向依赖了 app 层 ${importedRelative}`);
    }
  }
}

function isWholeStoreSelectorCall(node) {
  if (node.arguments.length === 0) return true;
  const firstArg = node.arguments[0];
  if (
    firstArg.kind === ts.SyntaxKind.UndefinedKeyword ||
    (ts.isIdentifier(firstArg) && firstArg.text === "undefined")
  ) {
    return true;
  }
  if (ts.isArrowFunction(firstArg) && firstArg.parameters.length === 1) {
    const param = firstArg.parameters[0];
    if (ts.isIdentifier(param.name) && ts.isIdentifier(firstArg.body) && firstArg.body.text === param.name.text) {
      return true;
    }
  }
  return false;
}

function inspectNodes(sourceFile, relativeFile) {
  const visit = (node) => {
    if (ts.isIdentifier(node)) {
      let symbol = checker.getSymbolAtLocation(node);
      if (symbol?.flags & ts.SymbolFlags.Alias) symbol = checker.getAliasedSymbol(symbol);
      if (symbol) {
        const references = symbolReferences.get(symbol) ?? new Set();
        references.add(relativeFile);
        symbolReferences.set(symbol, references);
      }
    }

    if (
      ts.isCallExpression(node) &&
      (node.expression.kind === ts.SyntaxKind.ImportKeyword ||
        (ts.isIdentifier(node.expression) && node.expression.text === "require")) &&
      node.arguments.length > 0 &&
      ts.isStringLiteral(node.arguments[0]) &&
      isBannedWebglSpecifier(node.arguments[0].text)
    ) {
      violations.push(`${formatLineLocation(sourceFile, node, relativeFile)} 禁止动态导入 ${BANNED_XTERM_WEBGL}`);
    }

    if (
      relativeFile === "src/app/AppShell.tsx" &&
      ts.isCallExpression(node) &&
      ts.isIdentifier(node.expression) &&
      /^use[A-Z]\w*Store$/.test(node.expression.text) &&
      isWholeStoreSelectorCall(node)
    ) {
      violations.push(
        `${formatLineLocation(sourceFile, node, relativeFile)} 禁止在 AppShell.tsx 中整包订阅 ${node.expression.text}()，请传入精确 selector`,
      );
    }

    if (
      !isTestFile(relativeFile) &&
      ts.isCallExpression(node) &&
      ts.isIdentifier(node.expression) &&
      ["invokeTauri", "invokeTypedTauri"].includes(node.expression.text) &&
      node.arguments.length > 0 &&
      ts.isStringLiteral(node.arguments[0])
    ) {
      const command = node.arguments[0].text;
      const owners = commandOwners.get(command) ?? new Set();
      owners.add(relativeFile);
      commandOwners.set(command, owners);
    }
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
}

function collectSpecFiles(dir) {
  const results = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.isDirectory()) {
      if (IGNORED_E2E_DIRS.has(entry.name)) continue;
      results.push(...collectSpecFiles(path.join(dir, entry.name)));
      continue;
    }
    if (/\.spec\.[cm]?[jt]sx?$/.test(entry.name)) {
      results.push(path.join(dir, entry.name));
    }
  }
  return results;
}

function inspectE2ESpecFiles() {
  for (const specFile of collectSpecFiles(projectRoot)) {
    const relativeFile = relativeProjectPath(specFile);
    const content = fs.readFileSync(specFile, "utf8");
    const scriptKind = specFile.endsWith("x") ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
    const ast = ts.createSourceFile(specFile, content, ts.ScriptTarget.Latest, true, scriptKind);
    const visit = (node) => {
      if (
        ts.isCallExpression(node) &&
        ts.isPropertyAccessExpression(node.expression) &&
        node.expression.name.text === "waitForTimeout"
      ) {
        violations.push(
          `${formatLineLocation(ast, node, relativeFile)} 禁止在 E2E 用例中使用 ${node.expression.getText(ast)}() 固定等待`,
        );
      }
      ts.forEachChild(node, visit);
    };
    visit(ast);
  }
}

function inspectWindowsIcon() {
  const icoRel = "src-tauri/icons/icon.ico";
  const icoPath = path.join(projectRoot, icoRel);
  if (!fs.existsSync(icoPath)) {
    violations.push(`缺少 Windows 应用图标文件 ${icoRel}`);
    return;
  }
  const buf = fs.readFileSync(icoPath);
  if (buf.length < 6) {
    violations.push(`${icoRel} 文件头损坏（长度不足 6 字节）`);
    return;
  }
  const reserved = buf.readUInt16LE(0);
  const type = buf.readUInt16LE(2);
  const count = buf.readUInt16LE(4);
  if (reserved !== 0 || type !== 1 || count === 0) {
    violations.push(`${icoRel} 不是合法 ICO 文件（reserved=${reserved}, type=${type}, count=${count}）`);
    return;
  }
  const directoryEnd = 6 + count * 16;
  if (buf.length < directoryEnd) {
    violations.push(`${icoRel} 图标目录截断（声明 ${count} 帧，文件长度 ${buf.length}）`);
    return;
  }
  const frameSizes = new Set();
  for (let i = 0; i < count; i++) {
    const offset = 6 + i * 16;
    const width = buf.readUInt8(offset) || 256;
    const height = buf.readUInt8(offset + 1) || 256;
    const bytesInRes = buf.readUInt32LE(offset + 8);
    const imageOffset = buf.readUInt32LE(offset + 12);
    if (bytesInRes === 0 || imageOffset < directoryEnd || imageOffset + bytesInRes > buf.length) {
      violations.push(`${icoRel} 第 ${i + 1} 帧偏移或字节大小越界（offset=${imageOffset}, size=${bytesInRes}）`);
      continue;
    }
    if (width === height) frameSizes.add(width);
  }
  const missing = REQUIRED_ICO_FRAMES.filter((size) => !frameSizes.has(size));
  if (missing.length > 0) {
    violations.push(
      `${icoRel} 缺少标准 Windows 图标帧：${missing.join(", ")}（当前仅包含：${[...frameSizes].sort((a, b) => a - b).join(", ")}）`,
    );
  }
}

function inspectDuplicateCommandOwnership() {
  for (const [command, owners] of commandOwners) {
    if (owners.size > 1) {
      violations.push(`Tauri command "${command}" 分散在多个前端模块：${[...owners].sort().join(", ")}`);
    }
  }
}

function inspectUnusedExports() {
  for (const sourceFile of sourceFiles) {
    const relativeFile = relativeProjectPath(sourceFile.fileName);
    if (isTestFile(relativeFile)) continue;
    const moduleSymbol = checker.getSymbolAtLocation(sourceFile);
    if (!moduleSymbol) continue;

    for (const exportedSymbol of checker.getExportsOfModule(moduleSymbol)) {
      let target = exportedSymbol;
      if (target.flags & ts.SymbolFlags.Alias) target = checker.getAliasedSymbol(target);
      const declarations = target.getDeclarations() ?? [];
      if (!declarations.some((declaration) => declaration.getSourceFile() === sourceFile)) continue;
      const references = symbolReferences.get(target) ?? new Set();
      const externallyReferenced = [...references].some((referenceFile) => referenceFile !== relativeFile);
      if (!externallyReferenced) {
        violations.push(`${relativeFile} 导出 "${exportedSymbol.getName()}"，但项目内没有外部引用`);
      }
    }
  }
}

function resolveRelativeSourceFile(importer, specifier) {
  if (!specifier.startsWith(".")) return null;
  const base = path.resolve(path.dirname(importer), specifier);
  for (const candidate of [
    base,
    `${base}.ts`,
    `${base}.tsx`,
    path.join(base, "index.ts"),
    path.join(base, "index.tsx"),
  ]) {
    if (fs.existsSync(candidate) && fs.statSync(candidate).isFile()) return candidate;
  }
  return null;
}

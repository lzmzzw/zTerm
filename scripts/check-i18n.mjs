// Author: Liz
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import ts from "typescript";

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const i18nRelPath = "src/features/settings/i18n.ts";
const domI18nRelPath = "src/features/settings/domI18n.ts";
const INTENTIONAL_ENUS_HAN_KEYS = new Set(["chinese"]);
const HAN_RE = /\p{Script=Han}/u;
const PLACEHOLDER_RE = /\{([a-zA-Z_]\w*)\}/g;

const violations = [];

const zhMap = new Map();
const enMap = new Map();

inspectI18nDictionaries();
inspectDomI18n();
inspectSourceCalls();

if (violations.length > 0) {
  console.error("i18n 检查未通过：");
  for (const violation of violations.sort()) console.error(`- ${violation}`);
  process.exitCode = 1;
} else {
  console.log(`i18n 检查通过：zhCN/enUS 共 ${zhMap.size} 条键值与占位符一致，DOM i18n 规则与 t() 调用无异常。`);
}

function relativeProjectPath(fileName) {
  return path.relative(projectRoot, fileName).replaceAll("\\", "/");
}

function formatLocation(sourceFile, node, relativeFile) {
  const { line } = sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile));
  return `${relativeFile}:${line + 1}`;
}

function unwrapExpression(expr) {
  let current = expr;
  while (
    current &&
    (ts.isSatisfiesExpression(current) || ts.isAsExpression(current) || ts.isParenthesizedExpression(current))
  ) {
    current = current.expression;
  }
  return current;
}

function readPropertyName(nameNode) {
  if (ts.isIdentifier(nameNode) || ts.isStringLiteral(nameNode) || ts.isNumericLiteral(nameNode)) {
    return nameNode.text;
  }
  return null;
}

function readStaticString(node) {
  if (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node)) {
    return node.text;
  }
  return null;
}

function extractPlaceholders(value) {
  return [...new Set([...value.matchAll(PLACEHOLDER_RE)].map((match) => match[1]))].sort();
}

function inspectI18nDictionaries() {
  const fullPath = path.join(projectRoot, i18nRelPath);
  if (!fs.existsSync(fullPath)) {
    violations.push(`缺少字典文件 ${i18nRelPath}`);
    return;
  }
  const sourceFile = ts.createSourceFile(
    fullPath,
    fs.readFileSync(fullPath, "utf8"),
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TS,
  );

  let dictionariesObj = null;
  const findDictionaries = (node) => {
    if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.name.text === "dictionaries" && node.initializer) {
      const unwrapped = unwrapExpression(node.initializer);
      if (ts.isObjectLiteralExpression(unwrapped)) {
        dictionariesObj = unwrapped;
      }
    }
    ts.forEachChild(node, findDictionaries);
  };
  findDictionaries(sourceFile);

  if (!dictionariesObj) {
    violations.push(`${i18nRelPath} 未找到 dictionaries 对象字面量`);
    return;
  }

  const localeTargets = new Map([
    ["zhCN", zhMap],
    ["enUS", enMap],
  ]);

  for (const prop of dictionariesObj.properties) {
    if (!ts.isPropertyAssignment(prop)) continue;
    const localeName = readPropertyName(prop.name);
    const targetMap = localeName ? localeTargets.get(localeName) : null;
    if (!targetMap) continue;
    const localeObj = unwrapExpression(prop.initializer);
    if (!ts.isObjectLiteralExpression(localeObj)) {
      violations.push(`${formatLocation(sourceFile, prop, i18nRelPath)} 语言字典 ${localeName} 不是对象字面量`);
      continue;
    }
    for (const entry of localeObj.properties) {
      if (!ts.isPropertyAssignment(entry)) continue;
      const key = readPropertyName(entry.name);
      const value = readStaticString(entry.initializer);
      if (!key) continue;
      const loc = formatLocation(sourceFile, entry, i18nRelPath);
      if (targetMap.has(key)) {
        violations.push(`${loc} ${localeName} 存在重复键 "${key}"`);
        continue;
      }
      if (value === null) {
        violations.push(`${loc} ${localeName}.${key} 的值必须是静态字符串`);
        continue;
      }
      if (!value.trim()) {
        violations.push(`${loc} ${localeName}.${key} 翻译值不能为空`);
      }
      if (localeName === "enUS" && HAN_RE.test(value) && !INTENTIONAL_ENUS_HAN_KEYS.has(key)) {
        violations.push(`${loc} enUS.${key} 包含未翻译的中文字符: ${JSON.stringify(value)}`);
      }
      targetMap.set(key, value);
    }
  }

  if (zhMap.size === 0 || enMap.size === 0) {
    violations.push(`${i18nRelPath} 必须同时包含非空的 zhCN 和 enUS 字典`);
    return;
  }

  for (const [key, zhValue] of zhMap) {
    if (!enMap.has(key)) {
      violations.push(`${i18nRelPath} enUS 缺少翻译键 "${key}"`);
      continue;
    }
    const enValue = enMap.get(key);
    const zhPlaceholders = extractPlaceholders(zhValue);
    const enPlaceholders = extractPlaceholders(enValue);
    if (zhPlaceholders.join(",") !== enPlaceholders.join(",")) {
      violations.push(
        `${i18nRelPath} 键 "${key}" 占位符不一致：zhCN=[${zhPlaceholders.join(", ")}], enUS=[${enPlaceholders.join(", ")}]`,
      );
    }
  }

  for (const key of enMap.keys()) {
    if (!zhMap.has(key)) {
      violations.push(`${i18nRelPath} enUS 存在多余翻译键 "${key}"（zhCN 中缺失）`);
    }
  }
}

function inspectDomI18n() {
  const fullPath = path.join(projectRoot, domI18nRelPath);
  if (!fs.existsSync(fullPath)) return;
  const sourceFile = ts.createSourceFile(
    fullPath,
    fs.readFileSync(fullPath, "utf8"),
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TS,
  );

  const visit = (node) => {
    if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.initializer) {
      const unwrapped = unwrapExpression(node.initializer);
      if (node.name.text === "exact" && ts.isObjectLiteralExpression(unwrapped)) {
        const seen = new Set();
        for (const prop of unwrapped.properties) {
          if (!ts.isPropertyAssignment(prop)) continue;
          const key = readPropertyName(prop.name);
          const value = readStaticString(prop.initializer);
          const loc = formatLocation(sourceFile, prop, domI18nRelPath);
          if (!key) continue;
          if (seen.has(key)) violations.push(`${loc} domI18n exact 存在重复键 ${JSON.stringify(key)}`);
          seen.add(key);
          if (value === null || !value.trim()) {
            violations.push(`${loc} domI18n exact[${JSON.stringify(key)}] 必须是非空字符串`);
          } else if (HAN_RE.test(value)) {
            violations.push(`${loc} domI18n exact[${JSON.stringify(key)}] 目标翻译包含中文: ${JSON.stringify(value)}`);
          }
        }
      }

      if (node.name.text === "prefixes" && ts.isArrayLiteralExpression(unwrapped)) {
        const entries = [];
        for (const element of unwrapped.elements) {
          if (!ts.isArrayLiteralExpression(element) || element.elements.length !== 2) continue;
          const from = readStaticString(element.elements[0]);
          const to = readStaticString(element.elements[1]);
          const loc = formatLocation(sourceFile, element, domI18nRelPath);
          if (from === null || to === null || !from || !to) {
            violations.push(`${loc} domI18n prefixes 项必须是非空字符串二元组`);
            continue;
          }
          if (HAN_RE.test(to)) {
            violations.push(`${loc} domI18n prefixes 目标包含中文: ${JSON.stringify(to)}`);
          }
          entries.push({ from, to, loc });
        }
        for (let i = 0; i < entries.length; i++) {
          for (let j = i + 1; j < entries.length; j++) {
            if (entries[j].from.startsWith(entries[i].from)) {
              violations.push(
                `${entries[i].loc} domI18n prefixes 通用前缀 ${JSON.stringify(entries[i].from)} 位于具体前缀 ${JSON.stringify(entries[j].from)} 之前，会导致后者无法命中`,
              );
            }
          }
        }
      }

      if (node.name.text === "patterns" && ts.isArrayLiteralExpression(unwrapped)) {
        const seenRegex = new Set();
        for (const element of unwrapped.elements) {
          if (!ts.isArrayLiteralExpression(element) || element.elements.length < 1) continue;
          const regexNode = element.elements[0];
          if (ts.isRegularExpressionLiteral(regexNode)) {
            const rawRegex = regexNode.text;
            const loc = formatLocation(sourceFile, regexNode, domI18nRelPath);
            if (seenRegex.has(rawRegex)) {
              violations.push(`${loc} domI18n patterns 存在重复正则 ${rawRegex}`);
            }
            seenRegex.add(rawRegex);
          }
        }
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
}

function inspectSourceCalls() {
  const configPath = path.join(projectRoot, "tsconfig.json");
  const configFile = ts.readConfigFile(configPath, ts.sys.readFile);
  if (configFile.error) {
    throw new Error(ts.flattenDiagnosticMessageText(configFile.error.messageText, "\n"));
  }
  const parsed = ts.parseJsonConfigFileContent(configFile.config, ts.sys, projectRoot);
  const program = ts.createProgram(parsed.fileNames, parsed.options);

  for (const sourceFile of program.getSourceFiles()) {
    const relativeFile = relativeProjectPath(sourceFile.fileName);
    if (!relativeFile.startsWith("src/") || sourceFile.isDeclarationFile) continue;
    if (/\.(?:test|spec)\.[cm]?[jt]sx?$/.test(relativeFile)) continue;

    const visit = (node) => {
      if (
        ts.isJsxAttribute(node) &&
        ts.isIdentifier(node.name) &&
        node.name.text === "key" &&
        node.initializer &&
        ts.isJsxExpression(node.initializer) &&
        node.initializer.expression
      ) {
        const checkKeyExpr = (inner) => {
          if (ts.isCallExpression(inner) && ts.isIdentifier(inner.expression) && inner.expression.text === "t") {
            violations.push(`${formatLocation(sourceFile, inner, relativeFile)} 禁止在 React key 属性中使用 t()`);
          }
          ts.forEachChild(inner, checkKeyExpr);
        };
        checkKeyExpr(node.initializer.expression);
      }

      if (
        ts.isCallExpression(node) &&
        ts.isIdentifier(node.expression) &&
        node.expression.text === "t" &&
        node.arguments.length >= 2
      ) {
        const keyArg = node.arguments[1];
        const keyLiteral = readStaticString(keyArg);
        if (keyLiteral !== null) {
          const loc = formatLocation(sourceFile, node, relativeFile);
          if (!zhMap.has(keyLiteral) || !enMap.has(keyLiteral)) {
            violations.push(`${loc} t() 引用了未定义翻译键 "${keyLiteral}"`);
          } else {
            const requiredParams = extractPlaceholders(zhMap.get(keyLiteral));
            if (requiredParams.length > 0) {
              if (node.arguments.length < 3) {
                violations.push(
                  `${loc} t("${keyLiteral}") 缺少占位符参数对象（需要: ${requiredParams.join(", ")}）`,
                );
              } else if (ts.isObjectLiteralExpression(node.arguments[2])) {
                const hasSpread = node.arguments[2].properties.some((p) => ts.isSpreadAssignment(p));
                if (!hasSpread) {
                  const provided = new Set();
                  for (const prop of node.arguments[2].properties) {
                    if (ts.isPropertyAssignment(prop)) {
                      const name = readPropertyName(prop.name);
                      if (name) provided.add(name);
                    } else if (ts.isShorthandPropertyAssignment(prop)) {
                      provided.add(prop.name.text);
                    }
                  }
                  for (const required of requiredParams) {
                    if (!provided.has(required)) {
                      violations.push(`${loc} t("${keyLiteral}") 缺少参数字段 "${required}"`);
                    }
                  }
                }
              }
            }
          }
        }
      }

      ts.forEachChild(node, visit);
    };
    visit(sourceFile);
  }
}

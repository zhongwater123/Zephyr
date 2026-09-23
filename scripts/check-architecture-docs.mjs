import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import Ajv2020 from "ajv/dist/2020.js";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const configPath = path.join(root, "docs", "architecture", "architecture.config.json");
const impactMode = process.argv.includes("--impact");
const verboseImpact = process.argv.includes("--verbose");
const baseArgumentIndex = process.argv.indexOf("--base");
const baseRef = baseArgumentIndex >= 0 ? process.argv[baseArgumentIndex + 1] : undefined;

function repoPath(value) {
  return value.replaceAll("\\", "/").replace(/^\.\//, "");
}

function insideRoot(absolutePath) {
  const relative = path.relative(root, absolutePath);
  return relative === "" || (!relative.startsWith("..") && !path.isAbsolute(relative));
}

function readJson(absolutePath, label) {
  if (!existsSync(absolutePath)) throw new Error(`缺少 ${label}: ${repoPath(path.relative(root, absolutePath))}`);
  return JSON.parse(readFileSync(absolutePath, "utf8"));
}

function parseJsonFrontMatterText(contents, label = "document") {
  const match = contents.match(/^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/);
  if (!match) throw new Error(`${label}: 缺少 JSON front matter`);
  try {
    return { metadata: JSON.parse(match[1]), body: contents.slice(match[0].length) };
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    throw new Error(`${label}: JSON front matter 无效：${detail}`);
  }
}

function parseJsonFrontMatter(file) {
  return parseJsonFrontMatterText(readFileSync(file, "utf8"), repoPath(path.relative(root, file)));
}

function parseFeatureDossierText(contents, label = "dossier") {
  const marker = '<details id="dossier-metadata">';
  const count = contents.split(marker).length - 1;
  if (contents.startsWith("---")) {
    if (count) throw new Error(`${label}: Dossier 元数据只能声明一次`);
    return parseJsonFrontMatterText(contents, label);
  }
  if (count !== 1) throw new Error(`${label}: 需要唯一的 Dossier 元数据`);
  const match = contents.match(/^<details id="dossier-metadata">\r?\n<summary>[^\r\n]+<\/summary>\s*\r?\n```json\r?\n([\s\S]*?)\r?\n```\r?\n<\/details>\s*$/m);
  if (!match || match.index + match[0].length !== contents.length) {
    throw new Error(`${label}: Dossier 文末元数据格式无效`);
  }
  try {
    return { metadata: JSON.parse(match[1]), body: contents.slice(0, match.index) };
  } catch (error) {
    throw new Error(`${label}: Dossier JSON 元数据无效：${error.message}`);
  }
}

function loadArchitecture() {
  const config = readJson(configPath, "架构配置");
  const architectureDir = path.resolve(root, config.architectureDir);
  const featureDir = path.resolve(root, config.featureDir);
  const proposalDir = path.resolve(root, config.proposalDir);
  const postmortemDir = path.resolve(root, config.postmortemDir);
  for (const [label, directory] of [
    ["architectureDir", architectureDir],
    ["featureDir", featureDir],
    ["proposalDir", proposalDir],
    ["postmortemDir", postmortemDir],
  ]) {
    if (!insideRoot(directory)) throw new Error(`${label} 不能逃出仓库`);
    if (!existsSync(directory)) throw new Error(`缺少 ${label}: ${repoPath(path.relative(root, directory))}`);
  }
  return {
    config,
    architectureDir,
    featureDir,
    proposalDir,
    postmortemDir,
    map: readJson(path.resolve(root, config.codeMap), "代码地图"),
    schema: readJson(path.resolve(root, config.codeMapSchema), "代码地图 Schema"),
    featureSchema: readJson(path.resolve(root, config.featureSchema), "Feature Dossier Schema"),
    facts: readJson(path.resolve(root, config.facts), "架构事实"),
  };
}

function walk(directory, predicate = () => true) {
  const output = [];
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const absolute = path.join(directory, entry.name);
    if (entry.isDirectory()) output.push(...walk(absolute, predicate));
    if (entry.isFile() && predicate(absolute)) output.push(absolute);
  }
  return output;
}

function gitLines(args) {
  try {
    return execFileSync("git", args, {
      cwd: root,
      encoding: "utf8",
      // Git may emit platform line-ending advice; impact output should stay actionable.
      stdio: ["ignore", "pipe", "ignore"],
    })
      .split(/\r?\n/)
      .map(repoPath)
      .filter(Boolean);
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    throw new Error(`无法读取 Git 变更（${args.join(" ")}）：${detail}`);
  }
}

function changedFiles(base) {
  const files = [
    ...gitLines(["diff", "--name-only"]),
    ...gitLines(["diff", "--name-only", "--cached"]),
    ...gitLines(["ls-files", "--others", "--exclude-standard"]),
  ];
  if (base) files.push(...gitLines(["diff", "--name-only", `${base}...HEAD`]));

  return new Set(files);
}

function directSourceIds(map, changed) {
  const direct = new Set();
  for (const component of map.components) {
    if ([...changed].some((file) => component.source.some((entry) => sourceMatches(repoPath(entry), file)))) {
      direct.add(component.id);
    }
  }
  return direct;
}

function sourceAffectedIds(map, changed) {
  const affected = directSourceIds(map, changed);

  let expanded = true;
  while (expanded) {
    expanded = false;
    for (const component of map.components) {
      if (affected.has(component.id)) continue;
      if (component.dependsOn.some((id) => affected.has(id))) {
        affected.add(component.id);
        expanded = true;
      }
    }
  }
  return affected;
}

function changedSourceFilesSince(revision) {
  return new Set([
    ...gitLines(["diff", "--name-only", `${revision}...HEAD`]),
    ...gitLines(["diff", "--name-only"]),
    ...gitLines(["diff", "--name-only", "--cached"]),
    ...gitLines(["ls-files", "--others", "--exclude-standard"]),
  ]);
}

function revisionStillCoversSlice(revision, slice, map, cache = new Map()) {
  if (!cache.has(revision)) {
    try {
      cache.set(revision, sourceAffectedIds(map, changedSourceFilesSince(revision)));
    } catch {
      cache.set(revision, null);
    }
  }
  const affected = cache.get(revision);
  return affected instanceof Set && !slice.components.some((id) => affected.has(id));
}

function effectiveSliceFreshness(dossier, slice, map, cache = new Map()) {
  const coveredCapabilities = new Set();
  for (const evidence of dossier.metadata.evidence ?? []) {
    if (
      evidence.acceptanceIds.includes(slice.id) &&
      evidence.acceptanceCoverage?.some(
        (coverage) => coverage.acceptanceId === slice.id && coverage.coverage === "full",
      ) &&
      evidence.result === "pass" &&
      ["current", "revalidated"].includes(evidence.freshness) &&
      revisionStillCoversSlice(evidence.sourceRevision, slice, map, cache)
    ) {
      for (const capability of evidence.capabilities) coveredCapabilities.add(capability);
    }
  }
  if (slice.requiredEvidence.every((capability) => coveredCapabilities.has(capability))) {
    return "current";
  }

  const assessment = (dossier.metadata.impactAssessments ?? []).find(
    (entry) =>
      entry.outcome === "evidence_still_valid" &&
      entry.acceptanceIds.includes(slice.id) &&
      revisionStillCoversSlice(entry.assessedRevision, slice, map, cache),
  );
  return assessment ? "current_by_assessment" : "potentially_stale";
}

function sourceMatches(source, changed) {
  if (changed === source) return true;
  const absolute = path.join(root, source);
  return existsSync(absolute) && statSync(absolute).isDirectory() && changed.startsWith(`${source}/`);
}

function loadFeatureDossiers(featureDir) {
  return readdirSync(featureDir)
    .filter((name) => name.endsWith(".md") && name !== "README.md")
    .sort()
    .map((name) => {
      const file = path.join(featureDir, name);
      return { file, ...parseFeatureDossierText(readFileSync(file, "utf8"), repoPath(path.relative(root, file))) };
    });
}

function affectedValidationSlices(dossiers, affectedIds) {
  return dossiers.flatMap((dossier) =>
    (dossier.metadata.validationSlices ?? [])
      .filter((slice) => slice.components.some((id) => affectedIds.has(id)))
      .map((slice) => ({ featureId: dossier.metadata.featureId, sliceId: slice.id })),
  );
}

function runImpact(architecture) {
  if (baseArgumentIndex >= 0 && !baseRef) throw new Error("--base 需要 Git ref，例如 origin/main");
  const { map, featureDir } = architecture;
  const dossiers = loadFeatureDossiers(featureDir);
  const changed = changedFiles(baseRef);
  const directSource = directSourceIds(map, changed);
  const directDocs = new Set();
  const directlyChangedFeatures = new Set();

  for (const component of map.components) {
    const narrative = [...component.docs, ...(component.implementationGuides ?? []), ...component.adrs].map(repoPath);
    if ([...changed].some((file) => narrative.includes(file))) directDocs.add(component.id);
  }

  for (const dossier of dossiers) {
    const relative = repoPath(path.relative(root, dossier.file));
    if (!changed.has(relative)) continue;
    directlyChangedFeatures.add(dossier.metadata.featureId);
    for (const componentId of dossier.metadata.components ?? []) {
      directDocs.add(componentId);
    }
  }

  const reasons = new Map();
  for (const id of directSource) reasons.set(id, new Set(["源码直接变更"]));
  for (const id of directDocs) {
    if (!reasons.has(id)) reasons.set(id, new Set());
    reasons.get(id).add("文档或 ADR 直接变更");
  }

  let expanded = true;
  while (expanded) {
    expanded = false;
    for (const component of map.components) {
      if (reasons.has(component.id)) continue;
      const changedDependency = component.dependsOn.find((id) => reasons.has(id));
      if (changedDependency) {
        reasons.set(component.id, new Set([`依赖组件 ${changedDependency} 发生变化`]));
        expanded = true;
      }
    }
  }

  const affected = map.components.filter((component) => reasons.has(component.id));
  const baseSummary = baseRef ? `，包含 ${baseRef}...HEAD` : "";
  console.log(`架构影响分析：检测到 ${changed.size} 个文件${baseSummary}。`);
  if (affected.length === 0) {
    console.log("没有匹配到代码地图组件。若变更新增了架构边界，请先在 code-map.json 注册组件。");
    return;
  }

  const directIds = new Set([...directSource, ...directDocs]);
  const dossierCandidates = dossiers.filter(
    (dossier) =>
      directlyChangedFeatures.has(dossier.metadata.featureId) ||
      dossier.metadata.components.some((id) => directIds.has(id)),
  );
  const directComponents = affected.filter((component) => directIds.has(component.id));
  const conditionalViews = [...new Set(directComponents.flatMap((component) => component.docs))].sort();
  const conditionalGuides = [
    ...new Set(directComponents.flatMap((component) => component.implementationGuides ?? [])),
  ].sort();
  const conditionalAdrs = [...new Set(directComponents.flatMap((component) => component.adrs))].sort();

  console.log("\n最小上下文路由（不是文档完成清单）：");
  console.log("- 必读：AGENTS.md、受影响代码和测试。");
  if (dossierCandidates.length > 0) {
    console.log(
      `- 主 Dossier 候选：${dossierCandidates
        .map((dossier) => repoPath(path.relative(root, dossier.file)))
        .join(", ")}。仅跨组件/高风险任务读取任务范围内的一份主 Dossier。`,
    );
  } else {
    console.log("- 主 Dossier 候选：无；若这是新的跨组件/高风险用户功能，再判断是否需要创建 Dossier。");
  }
  console.log(
    `- 条件阅读 Current View：${conditionalViews.join(", ")}。仅当对应组件责任、依赖、外部边界或关键时序实际变化时打开。`,
  );
  if (conditionalAdrs.length > 0) {
    console.log(
      `- 条件阅读 ADR：${conditionalAdrs.join(", ")}。仅当长期决策边界可能被改变或违反时打开。`,
    );
  }
  if (conditionalGuides.length > 0) {
    console.log(
      `- 审计/排障参考：${conditionalGuides.join(", ")}。非规范性材料，不自动成为实现约束。`,
    );
  }

  console.log(
    `- 受影响组件：${affected.length} 个（直接源码 ${directSource.size}、直接文档 ${directDocs.size}、其余为依赖传播）。需要逐组件原因时使用 --verbose。`,
  );
  console.log("- 上述阅读入口来自直接命中；依赖传播继续参与证据审计，传播组件的文档仅在 --verbose 展开。");

  if (verboseImpact) {
    console.log("\n逐组件明细：");
    for (const component of affected) {
      console.log(`\n- ${component.id} — ${component.name} [${component.status}]`);
      console.log(`  Owner：${component.owner}`);
      console.log(`  命中原因：${[...reasons.get(component.id)].join("；")}`);
      console.log(`  触发条件：${component.changeTriggers.join("；")}`);
      console.log(`  条件阅读的视图：${component.docs.join(", ")}`);
      if (component.adrs.length > 0) console.log(`  条件阅读的 ADR：${component.adrs.join(", ")}`);
    }
  }

  const affectedIds = new Set(affected.map((component) => component.id));
  const impacted = dossiers.flatMap((dossier) =>
    dossier.metadata.validationSlices
      .filter((slice) => slice.components.some((id) => affectedIds.has(id)))
      .map((slice) => ({ dossier, slice })),
  );
  if (impacted.length > 0) {
    const cache = new Map();
    const blocking = [];
    const auditSummary = new Map();
    const auditDetails = [];
    for (const { dossier, slice } of impacted) {
      const effectiveFreshness = effectiveSliceFreshness(dossier, slice, map, cache);
      if (effectiveFreshness === "potentially_stale") {
        const key = `${dossier.metadata.featureId} — declaredStatus=${dossier.metadata.validationStatus}`;
        auditSummary.set(key, (auditSummary.get(key) ?? 0) + 1);
        auditDetails.push(
          `${dossier.metadata.featureId} / ${slice.id} — declaredStatus=${dossier.metadata.validationStatus}; effectiveFreshness=${effectiveFreshness}`,
        );
      }
      if (dossier.metadata.validationStatus === "validated" && effectiveFreshness === "potentially_stale") {
        blocking.push(`${dossier.metadata.featureId}/${slice.id}`);
      }
    }
    if (auditSummary.size > 0) {
      console.log("\n仅审计：Potentially Stale 验收摘要（不要求开发任务逐项读写，不自动修改证据状态）：");
      for (const [label, count] of auditSummary) console.log(`- ${label}；受影响切片 ${count} 个`);
      if (verboseImpact) {
        console.log("\n逐验收切片明细：");
        for (const detail of auditDetails) console.log(`- ${detail}`);
      } else {
        console.log("  使用 --verbose 查看逐切片明细。");
      }
    }
    if (blocking.length > 0) {
      console.error(`\nValidated 功能存在未评估的受影响验收：${blocking.join(", ")}`);
      process.exitCode = 1;
    }
  }
}

function markdownAnchorIds(contents) {
  const ids = new Set([...contents.matchAll(/<(?:a|details)\b[^>]*\bid=["']([^"']+)["']/g)].map((match) => match[1]));
  let fence;
  for (const line of contents.split(/\r?\n/)) {
    const delimiter = line.match(/^\s{0,3}(`{3,}|~{3,})/);
    if (delimiter) {
      if (!fence) fence = delimiter[1];
      else if (delimiter[1][0] === fence[0] && delimiter[1].length >= fence.length) fence = undefined;
      continue;
    }
    if (fence) continue;
    const heading = line.match(/^#{1,6}\s+(.+?)(?:\s+#+)?\s*$/);
    if (!heading) continue;
    const slug = heading[1].replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
      .replace(/<[^>]+>/g, "").toLowerCase()
      .replace(/[^\p{L}\p{M}\p{N}_\-\s]/gu, "").replace(/\s/g, "-");
    let id = slug;
    for (let suffix = 1; ids.has(id); suffix++) id = `${slug}-${suffix}`;
    ids.add(id);
  }
  return ids;
}

function validateRelativeLinks(markdownFiles, errors) {
  const linkPattern = /!?\[[^\]]*\]\(([^)]+)\)/g;
  const anchorCache = new Map();
  for (const file of markdownFiles) {
    const contents = readFileSync(file, "utf8");
    for (const match of contents.matchAll(linkPattern)) {
      let target = match[1].trim();
      if (target.startsWith("<") && target.endsWith(">")) target = target.slice(1, -1);
      target = target.split(/\s+"/, 1)[0];
      if (/^(https?:|mailto:)/i.test(target)) continue;
      const withoutAnchor = target.split("#", 1)[0].split("?", 1)[0];
      let decoded;
      let anchor;
      try {
        decoded = decodeURIComponent(withoutAnchor);
        anchor = target.includes("#") ? decodeURIComponent(target.slice(target.indexOf("#") + 1)) : "";
      } catch {
        errors.push(`${repoPath(path.relative(root, file))}: 无法解码链接 ${target}`);
        continue;
      }
      const resolved = decoded ? path.resolve(path.dirname(file), decoded) : file;
      if (!insideRoot(resolved)) {
        errors.push(`${repoPath(path.relative(root, file))}: 链接逃出仓库 ${target}`);
      } else if (!existsSync(resolved)) {
        errors.push(`${repoPath(path.relative(root, file))}: 失效链接 ${target}`);
      } else if (anchor && path.extname(resolved) === ".md") {
        if (!anchorCache.has(resolved)) anchorCache.set(resolved, markdownAnchorIds(readFileSync(resolved, "utf8")));
        if (!anchorCache.get(resolved).has(anchor)) {
          errors.push(`${repoPath(path.relative(root, file))}: 失效章节链接 ${target}`);
        }
      }
    }
  }
}

function validateFences(markdownFiles, errors) {
  for (const file of markdownFiles) {
    const contents = readFileSync(file, "utf8");
    const fences = contents.match(/^```/gm)?.length ?? 0;
    if (fences % 2 !== 0) errors.push(`${repoPath(path.relative(root, file))}: Markdown 代码围栏未闭合`);
  }
}

async function validateMermaid(markdownFiles, errors) {
  // Mermaid's flowchart parser initializes DOMPurify from a browser-like global.
  // happy-dom is already used by the frontend tests and avoids a Chromium dependency.
  const { Window } = await import("happy-dom");
  const browserWindow = new Window();
  globalThis.window = browserWindow;
  globalThis.document = browserWindow.document;
  Object.defineProperty(globalThis, "navigator", { value: browserWindow.navigator, configurable: true });
  const { default: mermaid } = await import("mermaid");
  mermaid.initialize({ startOnLoad: false, securityLevel: "strict" });
  let count = 0;
  for (const file of markdownFiles) {
    const contents = readFileSync(file, "utf8");
    for (const match of contents.matchAll(/```mermaid\s*\r?\n([\s\S]*?)```/g)) {
      count += 1;
      try {
        await mermaid.parse(match[1]);
      } catch (error) {
        const message = error instanceof Error ? error.message.split(/\r?\n/, 1)[0] : String(error);
        errors.push(`${repoPath(path.relative(root, file))}: Mermaid 图 ${count} 语法错误：${message}`);
      }
    }
  }
  return count;
}

function validateAdrs(architectureDir, errors) {
  const adrDir = path.join(architectureDir, "adr");
  const index = readFileSync(path.join(adrDir, "README.md"), "utf8");
  const files = readdirSync(adrDir)
    .filter((name) => /^\d{4}-[a-z0-9-]+\.md$/.test(name))
    .sort();

  for (const name of files) {
    const contents = readFileSync(path.join(adrDir, name), "utf8");
    const number = name.slice(0, 4);
    if (!contents.startsWith(`# ADR-${number}`)) {
      errors.push(`docs/architecture/adr/${name}: 标题编号与文件名不一致`);
    }
    if (!/^- Status: (Proposed|Accepted|Rejected|Deprecated|Superseded)$/m.test(contents)) {
      errors.push(`docs/architecture/adr/${name}: 缺少合法 Status`);
    }
    if (!/^- Date: \d{4}-\d{2}-\d{2}$/m.test(contents)) {
      errors.push(`docs/architecture/adr/${name}: 缺少 ISO Date`);
    }
    if (!/^- Deciders: .+$/m.test(contents)) {
      errors.push(`docs/architecture/adr/${name}: 缺少 Deciders`);
    }
    if (Number(number) >= 9) {
      for (const field of ["Drivers", "Related features", "Assumptions", "Evidence"]) {
        if (!new RegExp(`^- ${field}: .+`, "m").test(contents)) {
          errors.push(`docs/architecture/adr/${name}: 缺少 ${field}`);
        }
      }
    }
    if (!index.includes(`(${name})`)) {
      errors.push(`docs/architecture/adr/${name}: 未登记在 ADR 索引`);
    }
  }
  return files.length;
}

function validateDependencyGraph(map, errors) {
  const ids = new Set(map.components.map((component) => component.id));
  for (const component of map.components) {
    for (const dependency of component.dependsOn) {
      if (!ids.has(dependency)) errors.push(`${component.id}: dependsOn 引用了未知组件 ${dependency}`);
      if (dependency === component.id) errors.push(`${component.id}: 不能依赖自身`);
    }
  }

  const visiting = new Set();
  const visited = new Set();
  function visit(id, trail) {
    if (visiting.has(id)) {
      errors.push(`组件依赖形成环：${[...trail, id].join(" -> ")}`);
      return;
    }
    if (visited.has(id)) return;
    visiting.add(id);
    const component = map.components.find((entry) => entry.id === id);
    for (const dependency of component?.dependsOn ?? []) visit(dependency, [...trail, id]);
    visiting.delete(id);
    visited.add(id);
  }
  for (const id of ids) visit(id, []);
}

function validateSourceCoverage(config, map, errors) {
  const mappedSources = [...new Set(map.components.flatMap((component) => component.source).map(repoPath))];
  const productionFiles = [];

  for (const rule of config.sourceCoverage) {
    const coverageRoot = path.resolve(root, rule.root);
    if (!insideRoot(coverageRoot) || !existsSync(coverageRoot)) {
      errors.push(`sourceCoverage root 无效：${rule.root}`);
      continue;
    }
    productionFiles.push(
      ...walk(coverageRoot, (absolute) => {
        const name = path.basename(absolute);
        return rule.extensions.includes(path.extname(name)) &&
          !rule.excludeSuffixes.some((suffix) => name.endsWith(suffix));
      }).map((absolute) => repoPath(path.relative(root, absolute))),
    );
  }

  const unmapped = productionFiles.filter(
    (file) => !mappedSources.some((source) => sourceMatches(source, file)),
  );
  for (const file of unmapped) errors.push(`生产源码未映射到组件：${file}`);
  return { mapped: productionFiles.length - unmapped.length, total: productionFiles.length };
}

function escapeRegex(value) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function evaluateArithmetic(expression) {
  const normalized = expression.replaceAll("_", "").trim();
  if (!/^[0-9+\-*/%()\s]+$/.test(normalized)) throw new Error(`不支持的常量表达式：${expression}`);
  // The character allow-list above prevents identifiers, property access, strings and calls.
  const value = Function(`"use strict"; return (${normalized});`)();
  if (!Number.isFinite(value)) throw new Error(`常量表达式不是有限数值：${expression}`);
  return value;
}

function readRustConstant(fact) {
  const absolute = path.resolve(root, fact.source.path);
  const contents = readFileSync(absolute, "utf8");
  const pattern = new RegExp(`(?:pub\\s+)?const\\s+${escapeRegex(fact.source.symbol)}\\s*:[^=]+?=\\s*([^;]+);`);
  const match = contents.match(pattern);
  if (!match) throw new Error(`找不到常量 ${fact.source.symbol}`);
  let expression = match[1].trim();
  if (fact.source.wrapper) {
    const wrapper = new RegExp(`^${escapeRegex(fact.source.wrapper)}\\((.*)\\)$`);
    const wrapped = expression.match(wrapper);
    if (!wrapped) throw new Error(`常量 ${fact.source.symbol} 不符合 wrapper ${fact.source.wrapper}`);
    expression = wrapped[1];
  }
  return evaluateArithmetic(expression);
}

function validateFacts(factsDocument, markdownFiles, errors) {
  const ids = new Set();
  const markdown = markdownFiles.map((file) => readFileSync(file, "utf8")).join("\n");
  const markerIds = new Set(
    [...markdown.matchAll(/\[fact:([a-z0-9.-]+)\]/g)].map((match) => match[1]),
  );

  for (const fact of factsDocument.facts ?? []) {
    if (ids.has(fact.id)) errors.push(`architecture-facts.json: 重复 fact ID ${fact.id}`);
    ids.add(fact.id);
    try {
      const actual = readRustConstant(fact);
      if (actual !== fact.value) {
        errors.push(`${fact.id}: 代码值为 ${actual}，事实清单值为 ${fact.value}`);
      }
    } catch (error) {
      errors.push(`${fact.id}: ${error instanceof Error ? error.message : String(error)}`);
    }

    if (!markerIds.has(fact.id)) errors.push(`${fact.id}: 缺少 Markdown fact marker`);
    for (const mention of fact.mentions ?? []) {
      const absolute = path.resolve(root, mention.path);
      if (!insideRoot(absolute) || !existsSync(absolute)) {
        errors.push(`${fact.id}: mention 路径不存在 ${mention.path}`);
        continue;
      }
      const token = mention.token
        .replaceAll("{value}", String(fact.value))
        .replaceAll("{display}", fact.display);
      if (!readFileSync(absolute, "utf8").includes(token)) {
        errors.push(`${fact.id}: ${mention.path} 缺少当前值文本“${token}”`);
      }
    }
  }
  for (const id of markerIds) {
    if (!ids.has(id)) errors.push(`Markdown 使用了未登记 fact marker ${id}`);
  }
  return ids.size;
}

function validateFeatureDossiers(dossiers, validateFeature, componentIds, adrIds, errors) {
  const featureIds = new Set();
  const requiredHeadings = [
    "用户目标",
    "验收场景",
    "明确不规定的实现",
    "局部假设",
    "架构决策",
    "当前实现入口",
    "验证状态",
    "澄清历史",
  ];

  for (const dossier of dossiers) {
    const label = repoPath(path.relative(root, dossier.file));
    if (!validateFeature(dossier.metadata)) {
      for (const error of validateFeature.errors ?? []) {
        errors.push(`${label}: metadata${error.instancePath || "/"} ${error.message}`);
      }
      continue;
    }

    const metadata = dossier.metadata;
    if (featureIds.has(metadata.featureId)) errors.push(`${label}: 重复 Feature ID ${metadata.featureId}`);
    featureIds.add(metadata.featureId);

    if (metadata.implementationReview.worktreeState === "dirty" && !(metadata.implementationReview.changedPaths?.length > 0)) {
      errors.push(`${label}: dirty implementationReview 必须记录 changedPaths`);
    }
    try {
      gitLines(["rev-parse", "--verify", `${metadata.implementationReview.sourceRevision}^{commit}`]);
    } catch {
      errors.push(`${label}: implementationReview.sourceRevision 无法解析 ${metadata.implementationReview.sourceRevision}`);
    }

    const sliceIds = new Set();
    for (const componentId of metadata.components) {
      if (!componentIds.has(componentId)) errors.push(`${label}: 引用未知组件 ${componentId}`);
    }
    for (const decision of metadata.decisions) {
      if (!adrIds.has(decision)) errors.push(`${label}: 引用未知 ADR ${decision}`);
    }
    for (const slice of metadata.validationSlices) {
      if (sliceIds.has(slice.id)) errors.push(`${label}: 重复验收 ID ${slice.id}`);
      sliceIds.add(slice.id);
      if (!dossier.body.includes(slice.id)) errors.push(`${label}: 正文未登记验收 ${slice.id}`);
      for (const componentId of slice.components) {
        if (!componentIds.has(componentId)) errors.push(`${label}: ${slice.id} 引用未知组件 ${componentId}`);
      }
    }

    const evidenceIds = new Set();
    for (const evidence of metadata.evidence) {

      if (evidenceIds.has(evidence.id)) errors.push(`${label}: 重复证据 ID ${evidence.id}`);
      evidenceIds.add(evidence.id);
      for (const acceptanceId of evidence.acceptanceIds) {
        if (!sliceIds.has(acceptanceId)) errors.push(`${label}: ${evidence.id} 引用未知验收 ${acceptanceId}`);
      }
      const coverageIds = new Set();
      for (const coverage of evidence.acceptanceCoverage) {
        if (coverageIds.has(coverage.acceptanceId)) {
          errors.push(`${label}: ${evidence.id} 重复声明验收覆盖 ${coverage.acceptanceId}`);
        }
        coverageIds.add(coverage.acceptanceId);
        if (!evidence.acceptanceIds.includes(coverage.acceptanceId)) {
          errors.push(`${label}: ${evidence.id} 的 acceptanceCoverage 包含未关联验收 ${coverage.acceptanceId}`);
        }
        if (coverage.coverage === "full" && evidence.result !== "pass") {
          errors.push(`${label}: ${evidence.id} 只有 result=pass 才能声明 full 覆盖 ${coverage.acceptanceId}`);
        }
      }
      for (const acceptanceId of evidence.acceptanceIds) {
        if (!coverageIds.has(acceptanceId)) {
          errors.push(`${label}: ${evidence.id} 未逐项声明 acceptanceCoverage ${acceptanceId}`);
        }
      }
    }

    const assessmentIds = new Set();
    for (const assessment of metadata.impactAssessments) {
      if (assessmentIds.has(assessment.id)) errors.push(`${label}: 重复影响评估 ID ${assessment.id}`);
      assessmentIds.add(assessment.id);
      for (const acceptanceId of assessment.acceptanceIds) {
        if (!sliceIds.has(acceptanceId)) errors.push(`${label}: ${assessment.id} 引用未知验收 ${acceptanceId}`);
      }
    }

    if (metadata.validationStatus === "validated") {
      for (const slice of metadata.validationSlices) {
        const capabilities = new Set(
          metadata.evidence
            .filter(
              (evidence) =>
                evidence.acceptanceIds.includes(slice.id) &&
                evidence.acceptanceCoverage.some(
                  (coverage) => coverage.acceptanceId === slice.id && coverage.coverage === "full",
                ) &&
                evidence.result === "pass" &&
                ["current", "revalidated"].includes(evidence.freshness),
            )
            .flatMap((evidence) => evidence.capabilities),
        );
        const missing = slice.requiredEvidence.filter((capability) => !capabilities.has(capability));
        if (missing.length > 0) errors.push(`${label}: validated 但 ${slice.id} 缺少证据能力 ${missing.join(", ")}`);
      }
    }

    for (const heading of requiredHeadings) {
      if (!dossier.body.includes(`## ${heading}`)) errors.push(`${label}: 缺少章节“${heading}”`);
    }
  }
  return featureIds;
}

function validateCurrentViews(architectureDir, errors) {
  const files = readdirSync(architectureDir)
    .filter((name) => /^c4-.*\.md$/.test(name) || ["runtime-views.md", "arc42-lean.md"].includes(name))
    .map((name) => path.join(architectureDir, name));
  for (const file of files) {
    const label = repoPath(path.relative(root, file));
    const { metadata } = parseJsonFrontMatter(file);
    if (metadata.viewStatus !== "current") errors.push(`${label}: Current 视图必须声明 viewStatus=current`);
    if (!["c4-view", "runtime-view", "arc42-view"].includes(metadata.documentType)) {
      errors.push(`${label}: 缺少合法 documentType`);
    }
    if (!/^[0-9a-f]{7,40}$/.test(metadata.sourceRevision ?? "")) {
      errors.push(`${label}: Current 视图必须绑定合法 sourceRevision`);
    } else {
      try {
        gitLines(["rev-parse", "--verify", `${metadata.sourceRevision}^{commit}`]);
      } catch {
        errors.push(`${label}: Current 视图 sourceRevision 无法解析 ${metadata.sourceRevision}`);
      }
    }
    if (!["clean", "dirty"].includes(metadata.worktreeState)) {
      errors.push(`${label}: Current 视图必须声明 worktreeState=clean|dirty`);
    }
    if (!["partial", "reviewed", "stale"].includes(metadata.reviewStatus)) {
      errors.push(`${label}: Current 视图必须声明 reviewStatus=partial|reviewed|stale`);
    }
    if (!/^\d{4}-\d{2}-\d{2}$/.test(metadata.reviewedAt ?? "")) {
      errors.push(`${label}: Current 视图必须记录 reviewedAt`);
    }
    if (!Array.isArray(metadata.knownDeviations)) {
      errors.push(`${label}: Current 视图必须记录 knownDeviations 数组`);
    } else if (metadata.reviewStatus === "reviewed" && metadata.knownDeviations.length > 0) {
      errors.push(`${label}: 存在 knownDeviations 时 reviewStatus 不能是 reviewed`);
    }
    if (metadata.worktreeState === "dirty" && !(metadata.changedPaths?.length > 0)) {
      errors.push(`${label}: dirty Current 视图必须记录 changedPaths`);
    }
  }
}

function validateImplementationClaims(config, dossiers, errors) {
  const dossierById = new Map(dossiers.map((dossier) => [dossier.metadata.featureId, dossier]));
  for (const check of config.implementationClaimChecks ?? []) {
    const dossier = dossierById.get(check.featureId);
    if (!dossier) {
      errors.push(`implementationClaimChecks: 未找到 Feature ${check.featureId}`);
      continue;
    }
    if (dossier.metadata.implementationStatus !== check.whenImplementationStatus) continue;
    for (const forbidden of check.forbiddenSourceTokens ?? []) {
      const absolute = path.resolve(root, forbidden.path);
      if (!insideRoot(absolute) || !existsSync(absolute)) {
        errors.push(`implementationClaimChecks: 路径不存在或逃出仓库 ${forbidden.path}`);
        continue;
      }
      if (readFileSync(absolute, "utf8").includes(forbidden.token)) {
        errors.push(
          `${check.featureId}: implementationStatus=${check.whenImplementationStatus} 但 ${forbidden.path} 仍包含禁用边界“${forbidden.token}”；${forbidden.reason}`,
        );
      }
    }
  }
}

function validateProposals(proposalDir, featureIds, errors) {
  const files = walk(proposalDir, (file) => file.endsWith(".md") && path.basename(file) !== "README.md");
  for (const file of files) {
    const label = repoPath(path.relative(root, file));
    const { metadata } = parseJsonFrontMatter(file);
    if (metadata.documentType !== "architecture-proposal" || metadata.viewStatus !== "proposed") {
      errors.push(`${label}: Proposal 必须声明 documentType=architecture-proposal 且 viewStatus=proposed`);
    }
    for (const field of ["owner", "createdAt", "revisitWhen"]) {
      if (typeof metadata[field] !== "string" || metadata[field].trim() === "") {
        errors.push(`${label}: 缺少 ${field}`);
      }
    }
    if (!/^\d{4}-\d{2}-\d{2}$/.test(metadata.createdAt ?? "")) {
      errors.push(`${label}: createdAt 必须是 ISO 日期`);
    }
    if (!Array.isArray(metadata.relatedFeatures)) {
      errors.push(`${label}: relatedFeatures 必须是数组`);
    } else {
      for (const featureId of metadata.relatedFeatures) {
        if (!featureIds.has(featureId)) errors.push(`${label}: 引用未知 Feature ${featureId}`);
      }
    }
  }
}

function validatePostmortems(postmortemDir, errors) {
  const files = walk(postmortemDir, (file) => file.endsWith(".md"));
  for (const file of files) {
    const label = repoPath(path.relative(root, file));
    const { metadata } = parseJsonFrontMatter(file);
    if (metadata.documentType !== "postmortem" || metadata.normative !== false) {
      errors.push(`${label}: Postmortem 必须声明 documentType=postmortem 且 normative=false`);
    }
    if (!/^\d{4}-\d{2}-\d{2}$/.test(metadata.incidentDate ?? "")) {
      errors.push(`${label}: incidentDate 必须是 ISO 日期`);
    }
    if (!Array.isArray(metadata.affectedRevisions) || metadata.affectedRevisions.length === 0) {
      errors.push(`${label}: affectedRevisions 不能为空`);
    }
  }
}

function validateProposalReferences(map, proposalPrefix, errors) {
  for (const component of map.components ?? []) {
    for (const documentPath of [...component.docs, ...component.adrs].map(repoPath)) {
      if (documentPath.startsWith(proposalPrefix)) {
        errors.push(`code-map.json: ${component.id} 不得引用 Proposed 文档 ${documentPath}`);
      }
    }
  }
}

function validateImplementationGuides(map, featureIds, errors) {
  const guidePaths = new Set(
    map.components.flatMap((component) => component.implementationGuides ?? []).map(repoPath),
  );
  for (const relative of guidePaths) {
    const file = path.resolve(root, relative);
    const { metadata } = parseJsonFrontMatter(file);
    if (
      metadata.documentType !== "implementation-guide" ||
      metadata.normative !== false ||
      metadata.viewStatus !== "current"
    ) {
      errors.push(`${relative}: Implementation Guide 必须声明 documentType=implementation-guide、normative=false、viewStatus=current`);
    }
    const sourceRevision = metadata.sourceRevision ?? "";
    if (!/^[0-9a-f]{7,40}$/.test(sourceRevision)) {
      errors.push(`${relative}: sourceRevision 必须是 Git revision`);
    } else {
      try {
        gitLines(["rev-parse", "--verify", `${sourceRevision}^{commit}`]);
      } catch {
        errors.push(`${relative}: sourceRevision 无法解析到本仓库提交 ${sourceRevision}`);
      }
    }
    if (!['clean', 'dirty'].includes(metadata.worktreeState)) {
      errors.push(`${relative}: worktreeState 必须是 clean 或 dirty`);
    }
    if (!['partial', 'reviewed', 'stale'].includes(metadata.reviewStatus)) {
      errors.push(`${relative}: reviewStatus 必须是 partial、reviewed 或 stale`);
    }
    if (!/^\d{4}-\d{2}-\d{2}$/.test(metadata.reviewedAt ?? "")) {
      errors.push(`${relative}: reviewedAt 必须是 ISO 日期`);
    }
    if (!Array.isArray(metadata.relatedFeatures)) {
      errors.push(`${relative}: relatedFeatures 必须是数组`);
    } else {
      for (const featureId of metadata.relatedFeatures) {
        if (!featureIds.has(featureId)) errors.push(`${relative}: 引用未知 Feature ${featureId}`);
      }
    }
    if (metadata.worktreeState === "dirty" && (!Array.isArray(metadata.changedPaths) || metadata.changedPaths.length === 0)) {
      errors.push(`${relative}: dirty Implementation Guide 必须记录 changedPaths`);
    }
  }
}

async function runCheck(architecture) {
  const {
    config,
    architectureDir,
    featureDir,
    proposalDir,
    postmortemDir,
    map,
    schema,
    featureSchema,
    facts,
  } = architecture;
  const errors = [];

  const ajv = new Ajv2020({
    allErrors: true,
    strict: true,
    formats: { date: /^\d{4}-\d{2}-\d{2}$/ },
  });
  const validateMap = ajv.compile(schema);
  const validateFeature = ajv.compile(featureSchema);
  if (!validateMap(map)) {
    for (const error of validateMap.errors ?? []) {
      errors.push(`code-map.schema: ${error.instancePath || "/"} ${error.message}`);
    }
  }

  for (const relative of config.requiredDocs) {
    if (!existsSync(path.join(architectureDir, relative))) {
      errors.push(`缺少必需文档 ${repoPath(path.relative(root, path.join(architectureDir, relative)))}`);
    }
  }

  const ids = new Set();
  for (const component of map.components ?? []) {
    if (ids.has(component.id)) errors.push(`code-map.json: 重复组件 ID ${component.id}`);
    ids.add(component.id);
    for (const field of ["source", "docs", "implementationGuides", "adrs"]) {
      for (const relativeValue of component[field] ?? []) {
        const relative = repoPath(relativeValue);
        const absolute = path.resolve(root, relative);
        if (!insideRoot(absolute)) {
          errors.push(`code-map.json: ${component.id} 路径逃出仓库 ${relative}`);
        } else if (!existsSync(absolute)) {
          errors.push(`code-map.json: ${component.id} 路径不存在 ${relative}`);
        }
      }
    }
  }

  const proposalPrefix = `${repoPath(path.relative(root, proposalDir))}/`;
  validateProposalReferences(map, proposalPrefix, errors);

  validateDependencyGraph(map, errors);
  const coverage = validateSourceCoverage(config, map, errors);
  const architectureMarkdownFiles = walk(architectureDir, (absolute) => absolute.endsWith(".md"));
  const currentMarkdownFiles = architectureMarkdownFiles.filter(
    (file) => !repoPath(path.relative(root, file)).startsWith(proposalPrefix),
  );
  const dossierMarkdownFiles = walk(featureDir, (absolute) => absolute.endsWith(".md"));
  const postmortemMarkdownFiles = walk(postmortemDir, (absolute) => absolute.endsWith(".md"));
  const entryMarkdownFiles = (config.knowledgeEntries ?? []).map((entry) => path.resolve(root, entry));
  const markdownFiles = [...new Set([
    ...architectureMarkdownFiles,
    ...dossierMarkdownFiles,
    ...postmortemMarkdownFiles,
    ...entryMarkdownFiles,
  ])];
  const markdown = currentMarkdownFiles.map((file) => readFileSync(file, "utf8")).join("\n");
  const documentedIds = new Set(
    [...markdown.matchAll(/\[component:([a-z0-9.-]+)\]/g)].map((match) => match[1]),
  );
  for (const id of ids) {
    if (!documentedIds.has(id)) errors.push(`组件 ${id} 没有 Markdown marker`);
  }
  for (const id of documentedIds) {
    if (!ids.has(id)) errors.push(`Markdown 使用了未注册组件 marker ${id}`);
  }


  const adrIds = new Set(
    readdirSync(path.join(architectureDir, "adr"))
      .filter((name) => /^\d{4}-[a-z0-9-]+\.md$/.test(name))
      .map((name) => `ADR-${name.slice(0, 4)}`),
  );
  const dossiers = loadFeatureDossiers(featureDir);
  const featureIds = validateFeatureDossiers(dossiers, validateFeature, ids, adrIds, errors);
  validateImplementationClaims(config, dossiers, errors);
  validateCurrentViews(architectureDir, errors);
  validateProposals(proposalDir, featureIds, errors);
  validatePostmortems(postmortemDir, errors);
  validateRelativeLinks(markdownFiles, errors);
  validateFences(markdownFiles, errors);
  validateImplementationGuides(map, featureIds, errors);
  const freshnessCache = new Map();
  for (const dossier of dossiers.filter((entry) => entry.metadata.validationStatus === "validated")) {
    for (const slice of dossier.metadata.validationSlices) {
      if (effectiveSliceFreshness(dossier, slice, map, freshnessCache) === "potentially_stale") {
        errors.push(`${dossier.metadata.featureId}/${slice.id}: declared validated 但有效证据为 potentially_stale；请重新验证或提交 impactAssessment`);
      }
    }
  }
  const mermaidCount = await validateMermaid(markdownFiles, errors);
  const adrCount = validateAdrs(architectureDir, errors);
  const factCount = validateFacts(facts, currentMarkdownFiles, errors);

  if (errors.length > 0) {
    console.error("文档结构与追踪关系检查失败：");
    for (const error of errors) console.error(`- ${error}`);
    process.exitCode = 1;
    return;
  }

  console.log(
    `文档结构与追踪关系检查通过：${map.components.length} 个组件，${coverage.mapped}/${coverage.total} 个生产源码文件，${dossiers.length} 份 Feature Dossier，${markdownFiles.length} 个 Markdown 文件，${mermaidCount} 张 Mermaid 图，${factCount} 条代码不变量，${adrCount} 条 ADR；该结果不证明架构语义或目标环境验收通过。`,
  );
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  try {
    const architecture = loadArchitecture();
    if (impactMode) runImpact(architecture);
    else await runCheck(architecture);
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  }
}

export { affectedValidationSlices, directSourceIds, sourceAffectedIds, effectiveSliceFreshness, loadFeatureDossiers, parseFeatureDossierText, parseJsonFrontMatterText, validateCurrentViews, validateFeatureDossiers, validateImplementationClaims, validatePostmortems, validateProposalReferences, validateProposals, validateRelativeLinks };

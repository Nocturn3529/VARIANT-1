'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const ts = require('typescript');

const root = path.resolve(__dirname, '..');
const source = path.join(root, 'frontend/main-deck/src');
const configPath = path.join(source, '../tsconfig.json');
const config = ts.readConfigFile(configPath, ts.sys.readFile);
const {fileNames, options} = ts.parseJsonConfigFileContent(config.config, ts.sys, path.dirname(configPath));
const program = ts.createProgram(fileNames, options);
const checker = program.getTypeChecker();
const files = fs.readdirSync(source, {recursive:true}).filter(file => /\.tsx?$/.test(file)).map(file => path.join(source,file));
const graph = new Map(files.map(file => [file, []]));
const fixture = path.join(source, 'fixture.ts');

function walk(node, inspect) {
  inspect(node);
  ts.forEachChild(node, child => walk(child, inspect));
}
for (const file of files) {
  walk(program.getSourceFile(file), node => {
    let ref;
    if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) ref = node.moduleSpecifier;
    if (ts.isCallExpression(node) && node.expression.kind === ts.SyntaxKind.ImportKeyword) ref = node.arguments[0];
    if (!ref || !ts.isStringLiteralLike(ref) || !ref.text.startsWith('.')) return;
    const base = path.resolve(path.dirname(file), ref.text);
    const target = [base, base + '.ts', base + '.tsx', path.join(base,'index.ts'), path.join(base,'index.tsx')].find(p => graph.has(p));
    if (target) graph.get(file).push(target);
  });
}
const reached = new Set();
function visit(file) {
  if (reached.has(file)) return;
  reached.add(file);
  for (const child of graph.get(file) || []) visit(child);
}
visit(path.join(source,'main.tsx'));
assert.ok(!reached.has(fixture), 'Keep development fixtures outside the production module graph');
assert.deepEqual(files.filter(file => !reached.has(file) && !file.endsWith('.d.ts') && file !== fixture), [], 'Orphan Deck modules');

function nameOf(node) {
  if (ts.isIdentifier(node)) return node.text;
  if (ts.isPropertyAccessExpression(node)) return node.name.text;
  if (ts.isElementAccessExpression(node) && ts.isStringLiteralLike(node.argumentExpression)) return node.argumentExpression.text;
  return '';
}
function collectTypes(type, values) {
  if (type?.isStringLiteral()) values.add(type.value);
  else if (type?.isUnion()) type.types.forEach(part => collectTypes(part, values));
}

function commandNames(node, values = new Set(), visited = new Set()) {
  if (!node || visited.has(node)) return values;
  visited.add(node);
  const type = checker.getTypeAtLocation(node);
  collectTypes(checker.getTypeOfPropertyOfType(type, 'type'), values);
  if (ts.isObjectLiteralExpression(node)) {
    for (let i = node.properties.length - 1; i >= 0; i--) {
      const prop = node.properties[i];
      if (ts.isSpreadAssignment(prop)) {
        const spread = checker.getTypeAtLocation(prop.expression);
        commandNames(prop.expression, values, visited);
        const key = checker.getPropertyOfType(spread, 'type');
        if (key && !(key.flags & ts.SymbolFlags.Optional)) break;
      } else if ((ts.isPropertyAssignment(prop) || ts.isShorthandPropertyAssignment(prop)) &&
                 (ts.isIdentifier(prop.name) || ts.isStringLiteralLike(prop.name)) && prop.name.text === 'type') {
        collectTypes(checker.getTypeAtLocation(prop.initializer || prop.name), values);
        break;
      }
    }
  } else if (ts.isIdentifier(node)) {
    const decl = checker.getSymbolAtLocation(node)?.valueDeclaration;
    if (decl && ts.isVariableDeclaration(decl) && (decl.parent.flags & ts.NodeFlags.Const)) commandNames(decl.initializer, values, visited);
  } else if (ts.isConditionalExpression(node)) {
    commandNames(node.whenTrue, values, visited);
    commandNames(node.whenFalse, values, visited);
  } else if (ts.isAsExpression(node) || ts.isSatisfiesExpression(node) || ts.isParenthesizedExpression(node)) {
    commandNames(node.expression, values, visited);
  }
  return values;
}

const moduleSendTypes = new Set(['state/createModuleStore.ts', 'state/settingsRequests.ts'].map(file => path.join(source,file)));
function sendsBackendCommand(call, callee, symbol) {
  const signature = checker.getResolvedSignature(call);
  const param = signature?.parameters[0];
  if (!param) return false;
  const type = checker.getTypeOfSymbolAtLocation(param, call);
  if (type.aliasSymbol?.name === 'WsCommand' || type.aliasSymbol?.name === 'ChatWsCommand') {
    return [callee, symbol?.name, signature.declaration?.name?.text].some(name => /^(?:send(?:[A-Z]\w*)?|st)$/.test(name || ''));
  }
  const owner = signature.declaration?.getSourceFile();
  return !!owner && moduleSendTypes.has(path.resolve(owner.fileName)) && !!checker.getPropertyOfType(type, 'type');
}

const retiredCommands = new Set(['goals:loops', ...['finish','archive','cancel','retry','verify','plan','create','start','continue'].map(action => 'goal:' + action)]);
const retiredCalls = new Set(['BrowserPopoutApp','setPreviewPopped','bindBrowserHostSurface','ensureTerminalStarted','appendTerminalOutput']);
const liveCommands = new Set();
for (const file of reached) {
  const ast = program.getSourceFile(file);
  walk(ast, node => {
    let violation;
    if (ts.isCallExpression(node)) {
      const callee = nameOf(node.expression);
      let symbol = checker.getSymbolAtLocation(node.expression);
      if (symbol && (symbol.flags & ts.SymbolFlags.Alias)) symbol = checker.getAliasedSymbol(symbol);
      if (retiredCalls.has(callee) || retiredCalls.has(symbol?.name)) violation = callee;
      if (['reg','register'].includes(callee) && node.arguments[0] && ts.isStringLiteralLike(node.arguments[0]) &&
          ['react-runtime-memory','react-runtime-goals'].includes(node.arguments[0].text)) violation = node.arguments[0].text;
      if (sendsBackendCommand(node, callee, symbol)) {
        for (const command of commandNames(node.arguments[0])) {
          if (retiredCommands.has(command) || command.startsWith('goals:loops:')) violation = command;
          liveCommands.add(command);
        }
      }
    } else if ((ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) && nameOf(node.tagName) === 'BrowserPopoutApp') {
      violation = 'BrowserPopoutApp';
    }
    if (violation) assert.fail(path.relative(root,file) + ':' + (ast.getLineAndCharacterOfPosition(node.getStart(ast)).line + 1) + ' uses retired ' + violation);
  });
}
for (const name of ['goal:submit','goal:control','goal:current:get']) assert.ok(liveCommands.has(name), 'Missing Goal command at a production sender: ' + name);

for (const file of ['memoryStore.ts','MemoryDestination.tsx','ui/fabricPresentation.ts','workbench/BrowserPopoutApp.tsx','styles/knowledge-surfaces.css','goalsStore.ts','GoalsDestination.tsx','chat/ComposerGoalPanel.tsx','styles/goals.css']) {
  assert.equal(fs.existsSync(path.join(source,file)), false, file + ' is retired');
}
for (const file of ['deck-preload.js','electron-deck-ipc.js','electron-app-boot.js']) {
  const ast = ts.createSourceFile(file, fs.readFileSync(path.join(root,file),'utf8'), ts.ScriptTarget.Latest, true);
  walk(ast, node => {
    if (!ts.isCallExpression(node)) return;
    const name = nameOf(node.expression), channel = node.arguments[0];
    if (!channel || !ts.isStringLiteralLike(channel)) return;
    if (['handle','on','once','send','invoke'].includes(name)) assert.doesNotMatch(channel.text, /^workbench:browser:(popout|location|closed)$/);
    if (name === 'exposeInMainWorld') assert.notEqual(channel.text, '__variant1BrowserPopout');
  });
}
for (const file of ['frontend/monitor.html','frontend/monitor.js','frontend/main-deck/popout.html']) assert.ok(fs.existsSync(path.join(root,file)));
console.log('Frontend reachability passed for ' + reached.size + ' modules and ' + liveCommands.size + ' outbound command types.');

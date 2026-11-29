// Metro config for the pnpm monorepo: watch the workspace root and resolve the
// shared Saqr protocol package / document contracts from source (mirrors tsconfig paths).
const path = require("node:path");
const { getDefaultConfig } = require("expo/metro-config");

const projectRoot = __dirname;
const workspaceRoot = path.resolve(projectRoot, "../..");
const config = getDefaultConfig(projectRoot);

config.watchFolders = [workspaceRoot];
config.resolver.nodeModulesPaths = [
  path.resolve(projectRoot, "node_modules"),
  path.resolve(workspaceRoot, "node_modules"),
];

const aliases = {
  "@tamma/document-contracts": path.resolve(workspaceRoot, "packages/document-contracts/src/index.ts"),
};
const protocolPrefix = "@tamma/saqr-protocol/";
const upstreamResolve = config.resolver.resolveRequest;

config.resolver.resolveRequest = (context, moduleName, platform) => {
  if (aliases[moduleName]) {
    return { type: "sourceFile", filePath: aliases[moduleName] };
  }
  if (moduleName.startsWith(protocolPrefix)) {
    const file = path.resolve(workspaceRoot, "packages/saqr-protocol/src", `${moduleName.slice(protocolPrefix.length)}.ts`);
    return { type: "sourceFile", filePath: file };
  }
  return (upstreamResolve ?? context.resolveRequest)(context, moduleName, platform);
};

module.exports = config;

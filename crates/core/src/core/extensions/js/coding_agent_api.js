const host = globalThis.__pixy_host;

export const defineTool = (tool) => tool;
export const VERSION = host.call("app.version", 0, null);
export const CONFIG_DIR_NAME = host.call("app.configDirName", 0, null);
export const getAgentDir = () => host.call("app.agentDir", 0, null);

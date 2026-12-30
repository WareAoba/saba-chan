import { useCommandCatalog } from '@gui/hooks/useInstanceCommands';
import { withCommandAliases } from '@gui/utils/commandRisk';
import { localizeCommands } from '@gui/utils/serverView';
import type { Module, Server, TFn, WebApi } from '../types';

export { mergeCommands } from '@gui/hooks/useInstanceCommands';
export { commandArgs, missingInputs } from '@gui/utils/commandSyntax';

export function useCommands(
    api: WebApi,
    server: Pick<Server, 'id' | 'module'>,
    moduleData: Partial<Module> | null | undefined,
    t: TFn,
) {
    const own = withCommandAliases(moduleData?.commands?.fields, moduleData?.command_aliases);
    const catalog = useCommandCatalog(api, server, own);
    return { ...catalog, commands: localizeCommands(t, server.module, catalog.commands) };
}

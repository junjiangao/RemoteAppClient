#!/usr/bin/env python3
"""Add session reuse and the local launch queue to a FreeRDP X11 source tree."""

import argparse
import re
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="FreeRDP source directory")
    args = parser.parse_args()
    x11 = args.source / "client/X11"
    rail_file = x11 / "xf_rail.c"
    loop_file = x11 / "xf_client.c"
    cli_file = x11 / "cli/xfreerdp.c"
    header_file = x11 / "remoteapp_session.h"
    try:
        rail = rail_file.read_text(encoding="utf-8")
        loop = loop_file.read_text(encoding="utf-8")
        cli = cli_file.read_text(encoding="utf-8")
        header = Path(__file__).with_name(header_file.name).read_bytes()
    except OSError as error:
        parser.error(str(error))

    include = '#include "remoteapp_session.h"'
    probe = "/remoteapp-session-version"
    dispatch = "xf_remoteapp_dispatch(xfc);"
    if include in rail and probe in cli and dispatch in loop and header_file.is_file():
        if header_file.read_bytes() != header:
            parser.error("the source tree contains a different revision of the extension")
        print("Shared RemoteApp extension already applied")
        return

    callback = re.search(
        r"static UINT\s+xf_rail_server_execute_result\([^{}]+\)\s*\{\n.*?^\}",
        rail,
        re.MULTILINE | re.DOTALL,
    )
    cli_entry = re.search(r"int main\(int argc, char\* argv\[\]\)\s*\{", cli)
    x11_header = '#include "xf_rail.h"'
    loop_hook = "		if (!handle_window_events(instance))\n			break;\n"
    if (not callback or not cli_entry or x11_header not in rail or x11_header not in loop
            or loop.count(loop_hook) != 1 or include in rail or probe in cli
            or dispatch in loop or header_file.exists() or "remoteapp_batch.h" in rail):
        parser.error("use a fresh, unmodified FreeRDP 2.x or 3.x X11 source tree")

    body = callback.group()
    error_branch = "	if (execResult->execResult != RAIL_EXEC_S_OK)"
    return_line = "	return CHANNEL_RC_OK;"
    if body.count(error_branch) != 1 or body.count(return_line) != 1:
        parser.error("unrecognized X11 RemoteApp result callback")
    body = body.replace(error_branch, """	const BOOL remoteapp_shared = getenv("REMOTEAPP_LAUNCH_QUEUE") != NULL;
	if (remoteapp_shared && (execResult->execResult != RAIL_EXEC_S_OK))
		return remoteapp_session_result(execResult);

""" + error_branch).replace(return_line, """	if (remoteapp_shared)
		return remoteapp_session_result(execResult);

""" + return_line)
    rail = (rail[:callback.start()] + body + rail[callback.end():]).replace(
        x11_header, x11_header + "\n" + include, 1
    )
    loop = loop.replace(x11_header, x11_header + "\n\nvoid xf_remoteapp_dispatch(xfContext* xfc);", 1)
    loop = loop.replace(loop_hook, loop_hook + "\n		" + dispatch + "\n", 1)
    detect = """\n	if ((argc == 2) && (strcmp(argv[1], "/remoteapp-session-version") == 0))
	{
		puts("remoteapp-session-v2");
		return 0;
	}
"""
    cli = (
        "#include <stdio.h>\n#include <string.h>\n\n"
        + cli[:cli_entry.end()] + detect + cli[cli_entry.end():]
    )
    header_file.write_bytes(header)
    rail_file.write_text(rail, encoding="utf-8")
    loop_file.write_text(loop, encoding="utf-8")
    cli_file.write_text(cli, encoding="utf-8")
    print("Shared RemoteApp extension applied")


if __name__ == "__main__":
    main()

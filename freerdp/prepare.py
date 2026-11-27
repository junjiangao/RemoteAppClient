#!/usr/bin/env python3
"""Add the shared RemoteApp launch queue to a FreeRDP X11 source tree."""

import argparse
import re
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="FreeRDP source directory")
    args = parser.parse_args()
    x11 = args.source / "client/X11"
    rail_file = x11 / "xf_rail.c"
    cli_file = x11 / "cli/xfreerdp.c"
    header_file = x11 / "remoteapp_batch.h"
    try:
        rail = rail_file.read_text(encoding="utf-8")
        cli = cli_file.read_text(encoding="utf-8")
        header = Path(__file__).with_name("remoteapp_batch.h").read_bytes()
    except OSError as error:
        parser.error(str(error))

    include = '#include "remoteapp_batch.h"'
    probe = "/remoteapp-batch-version"
    if include in rail and probe in cli and header_file.is_file():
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
    if (not callback or not cli_entry or '#include "xf_rail.h"' not in rail
            or include in rail or probe in cli or header_file.exists()):
        parser.error("expected an unmodified FreeRDP 2.x or 3.x X11 source tree")

    body = callback.group()
    error_branch = "\tif (execResult->execResult != RAIL_EXEC_S_OK)"
    return_line = "\treturn CHANNEL_RC_OK;"
    if body.count(error_branch) != 1 or body.count(return_line) != 1:
        parser.error("unrecognized X11 RemoteApp result callback")
    body = body.replace(error_branch, """	const char* remoteapp_manifest = getenv("REMOTEAPP_BATCH_MANIFEST");
	if (remoteapp_manifest && remoteapp_manifest[0] && (execResult->execResult != RAIL_EXEC_S_OK))
		return remoteapp_batch_result(context, remoteapp_manifest, execResult);

""" + error_branch).replace(return_line, """	if (remoteapp_manifest && remoteapp_manifest[0])
		return remoteapp_batch_result(context, remoteapp_manifest, execResult);

""" + return_line)
    rail = (rail[:callback.start()] + body + rail[callback.end():]).replace(
        '#include "xf_rail.h"', '#include "xf_rail.h"\n' + include, 1
    )
    detect = """\n	if ((argc == 2) && (strcmp(argv[1], "/remoteapp-batch-version") == 0))
	{
		puts("remoteapp-batch-v1");
		return 0;
	}
"""
    cli = (
        "#include <stdio.h>\n#include <string.h>\n\n"
        + cli[:cli_entry.end()] + detect + cli[cli_entry.end():]
    )
    header_file.write_bytes(header)
    rail_file.write_text(rail, encoding="utf-8")
    cli_file.write_text(cli, encoding="utf-8")
    print("Shared RemoteApp extension applied")


if __name__ == "__main__":
    main()

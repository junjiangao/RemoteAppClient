/*
 * Included by FreeRDP's X11 RAIL client. The Rust launcher owns and removes
 * the private manifest. Only the channel callback accesses the queue state.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <winpr/wlog.h>

#define REMOTEAPP_BATCH_TAG "com.freerdp.client.x11.remoteapp_batch"

static BOOL remoteapp_batch_read_line(FILE* manifest, char* buffer, int size)
{
	if (!fgets(buffer, size, manifest))
		return FALSE;
	const size_t length = strlen(buffer);
	if ((length == 0) || (buffer[length - 1] != '\n'))
		return FALSE;
	buffer[length - 1] = '\0';
	return TRUE;
}

static UINT remoteapp_batch_result(RailClientContext* context, const char* path,
                                    const RAIL_EXEC_RESULT_ORDER* result)
{
	/* The X11 executable has one RAIL channel and one outstanding Execute. */
	static long offset = 0;
	static unsigned int app = 1;
	static BOOL accepted = FALSE;

	if (result->execResult == RAIL_EXEC_S_OK)
	{
		accepted = TRUE;
		WLog_INFO(REMOTEAPP_BATCH_TAG, "RemoteApp launch %u accepted", app);
	}
	else
	{
		WLog_ERR(REMOTEAPP_BATCH_TAG,
		         "RemoteApp launch %u rejected: RAIL result 0x%04X, server error 0x%08X",
		         app, (unsigned int)result->execResult, (unsigned int)result->rawResult);
	}

	FILE* manifest = fopen(path, "rb");
	if (!manifest)
		return ERROR_OPEN_FAILED;
	if (fseek(manifest, offset, SEEK_SET) != 0)
	{
		fclose(manifest);
		return ERROR_INVALID_DATA;
	}

	/* Up to three UTF-8 bytes per UTF-16 code unit, plus newline and terminator. */
	char program[260 * 3 + 2];
	char arguments[8000 * 3 + 2];
	if (!remoteapp_batch_read_line(manifest, program, sizeof(program)))
	{
		const BOOL finished = feof(manifest) && (ftell(manifest) == offset);
		fclose(manifest);
		if (!finished)
			return ERROR_INVALID_DATA;
		return accepted ? CHANNEL_RC_OK : ERROR_OPEN_FAILED;
	}
	const BOOL valid = program[0] && remoteapp_batch_read_line(manifest, arguments, sizeof(arguments));
	offset = ftell(manifest);
	fclose(manifest);
	if (!valid || (offset < 0))
		return ERROR_INVALID_DATA;

	RAIL_EXEC_ORDER request = { 0 };
	request.RemoteApplicationProgram = program;
	request.RemoteApplicationArguments = arguments[0] ? arguments : NULL;
	if (strncmp(program, "||", 2) != 0)
		request.flags = RAIL_EXEC_FLAG_FILE;

	app++;
	WLog_INFO(REMOTEAPP_BATCH_TAG, "Requesting RemoteApp launch %u: %s", app, program);
	return context->ClientExecute(context, &request);
}

/* Included by the FreeRDP X11 RAIL client. Rust owns the private queue. */
#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <winpr/interlocked.h>
#include <winpr/sysinfo.h>
#include <winpr/wlog.h>

#define REMOTEAPP_SESSION_TAG "com.freerdp.client.x11.remoteapp_session"

/* FreeRDP 2 can report RAIL results on its channel thread. The main X11
 * thread alone advances the queue and sends new Execute requests. */
static volatile LONG remoteapp_ready;
static volatile LONG remoteapp_launch_number = 1;

static UINT remoteapp_session_result(const RAIL_EXEC_RESULT_ORDER* result)
{
	const unsigned int app = (unsigned int)InterlockedCompareExchange(&remoteapp_launch_number, 0, 0);
	if (result->execResult == RAIL_EXEC_S_OK)
		WLog_INFO(REMOTEAPP_SESSION_TAG, "RemoteApp launch %u accepted", app);
	else
		WLog_ERR(REMOTEAPP_SESSION_TAG,
		         "RemoteApp launch %u rejected: RAIL result 0x%04X, server error 0x%08X",
		         app, (unsigned int)result->execResult, (unsigned int)result->rawResult);

	InterlockedExchange(&remoteapp_ready, 1);
	return CHANNEL_RC_OK;
}

static BOOL remoteapp_read_line(FILE* manifest, char* buffer, int size)
{
	if (!fgets(buffer, size, manifest))
		return FALSE;
	const size_t length = strlen(buffer);
	if ((length == 0) || (buffer[length - 1] != '\n'))
		return FALSE;
	buffer[length - 1] = '\0';
	return TRUE;
}

void xf_remoteapp_dispatch(xfContext* xfc)
{
	static const char* directory;
	static BOOL initialized = FALSE;
	static ULONGLONG next_check;
	static unsigned long batch;
	static long offset;

	if (!initialized)
	{
		directory = getenv("REMOTEAPP_LAUNCH_QUEUE");
		initialized = TRUE;
	}
	if (!directory || !xfc->rail || (InterlockedCompareExchange(&remoteapp_ready, 0, 0) == 0))
		return;

	const ULONGLONG now = GetTickCount64();
	if (now < next_check)
		return;
	next_check = now + 120;

	char path[PATH_MAX];
	const int length = snprintf(path, sizeof(path), "%s/%lu", directory, batch);
	if ((length < 0) || ((size_t)length >= sizeof(path)))
		return;

	FILE* manifest = fopen(path, "rb");
	if (!manifest)
	{
		if (errno != ENOENT)
			WLog_ERR(REMOTEAPP_SESSION_TAG, "Could not open RemoteApp launch queue: %s",
			         strerror(errno));
		return;
	}

	/* A UTF-16 code unit needs at most three UTF-8 bytes, plus line terminators. */
	char program[260 * 3 + 2];
	char arguments[8000 * 3 + 2];
	if ((fseek(manifest, offset, SEEK_SET) != 0) ||
	    !remoteapp_read_line(manifest, program, sizeof(program)))
	{
		if (!feof(manifest) || (ftell(manifest) != offset))
			WLog_ERR(REMOTEAPP_SESSION_TAG, "Invalid RemoteApp queue file %lu", batch);
		fclose(manifest);
		batch++;
		offset = 0;
		return;
	}
	const BOOL valid = program[0] && remoteapp_read_line(manifest, arguments, sizeof(arguments));
	offset = ftell(manifest);
	fclose(manifest);
	if (!valid || (offset < 0))
	{
		WLog_ERR(REMOTEAPP_SESSION_TAG, "Invalid RemoteApp queue file %lu", batch);
		batch++;
		offset = 0;
		return;
	}

	RAIL_EXEC_ORDER request = { 0 };
	request.RemoteApplicationProgram = program;
	request.RemoteApplicationArguments = arguments[0] ? arguments : NULL;
	if (strncmp(program, "||", 2) != 0)
		request.flags = RAIL_EXEC_FLAG_FILE;

	const unsigned int app = (unsigned int)InterlockedIncrement(&remoteapp_launch_number);
	WLog_INFO(REMOTEAPP_SESSION_TAG, "Requesting RemoteApp launch %u: %s", app, program);
	InterlockedExchange(&remoteapp_ready, 0);
	const UINT status = xfc->rail->ClientExecute(xfc->rail, &request);
	if (status != CHANNEL_RC_OK)
	{
		WLog_ERR(REMOTEAPP_SESSION_TAG, "Could not send RemoteApp launch %u: %u", app, status);
		InterlockedExchange(&remoteapp_ready, 1);
	}
}

#include <windows.h>
#include <stdio.h>
#include <string.h>
#include <process.h>

static int send_all(HANDLE pipe, const char* text) {
    DWORD remaining = (DWORD)strlen(text);
    while (remaining > 0) {
        DWORD written;
        if (!WriteFile(pipe, text, remaining, &written, NULL) || written == 0) return 0;
        text += written;
        remaining -= written;
    }
    return 1;
}

int main(int argc, char** argv) {
    const char* request = NULL;
    const char* pipe_name = NULL;
    for (int i = 1; i + 1 < argc; i++) {
        if (strcmp(argv[i], "--event-pipe") == 0) pipe_name = argv[i + 1];
        if (strcmp(argv[i], "--request") == 0) request = argv[i + 1];
    }
    if (!pipe_name || !request) return 2;
    HANDLE events = CreateFileA(pipe_name, GENERIC_WRITE, 0, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (events == INVALID_HANDLE_VALUE) return 3;

    char frame[32768];
    snprintf(frame, sizeof(frame), "{\"type\":\"identity\",\"pid\":%d,\"attempt_id\":\"fixture\"}\n", _getpid());
    if (!send_all(events, frame)) return 3;
    char input[4096];
    if (!fgets(input, sizeof(input), stdin)) return 4;

    // A byte pipe can split a JSON line across reads.
    if (!send_all(events, "{\"type\":\"rea")) return 5;
    Sleep(60);
    if (!send_all(events, "dy\"}\n")) return 5;
    if (!fgets(input, sizeof(input), stdin)) return 5;
    printf("native stdout cannot corrupt private protocol\n");
    fflush(stdout);
    if (!send_all(events, "{\"type\":\"running\"}\n")) return 6;
    fgets(input, sizeof(input), stdin);

    FILE* src = fopen(request, "rb");
    if (!src) return 7;
    char body[32768];
    size_t n = fread(body, 1, sizeof(body) - 1, src);
    body[n] = 0;
    fclose(src);
    char* begin = strstr(body, "\"callbacks\":");
    if (!begin) return 7;
    begin = strchr(begin + 12, '"');
    if (!begin) return 7;
    char* end = begin + 1;
    while (*end) {
        if (*end == '\\' && end[1]) end += 2;
        else if (*end == '"') break;
        else end++;
    }
    end[1] = 0;
    snprintf(frame, sizeof(frame), "{\"type\":\"result\",\"report\":{\"attempt_id\":\"fixture\",\"outcome\":\"cancelled\",\"task_ids\":[],\"callbacks\":%s,\"callback_count\":0,\"enhanced_screenshot\":true}}\n", begin);
    if (!send_all(events, frame)) return 8;
    CloseHandle(events);
    return 0;
}

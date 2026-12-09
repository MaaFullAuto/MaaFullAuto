#include <stdint.h>
#include <stdlib.h>
#include <string.h>
typedef void (__cdecl *callback_t)(int32_t,const char*,void*);
static callback_t callback;
static void* context;
static int running;
static int task_id;
static char task[100];
#define API __declspec(dllexport)
API const char* AsstGetVersion(void) { return "v6.1.2"; }
API uint8_t AsstSetUserDir(const char* path) {return path!=NULL;}
API uint8_t AsstLoadResource(const char* path) {return path!=NULL;}
API uint8_t AsstSetStaticOption(int32_t id,const char* value) {return 1;}
API void* AsstCreateEx(callback_t cb,void* ctx) {callback=cb;context=ctx;return (void*)1;}
API void* AsstCreate(void) {return (void*)2;}
API void AsstDestroy(void* h) {if(h==(void*)2)return;callback=NULL;context=NULL;running=0;}
API void AsstSetConnectionExtras(const char* name,const char* params) {}
API uint8_t AsstSetInstanceOption(void* h,int32_t id,const char* value) {return id!=5 || strcmp(value,"0")==0;}
API uint8_t AsstConnect(void* h,const char* adb,const char* address,const char* preset) {
    if (strcmp(preset,"MuMuEmulator12")!=0) return 0;
    callback(2,strcmp(address,"ordinary")==0?"{\"what\":\"FastestWayToScreencap\",\"details\":{\"method\":\"Adb\"}}":"{\"what\":\"FastestWayToScreencap\",\"details\":{\"method\":\"MumuExtras\"}}",context);
    return 1;
}
API int32_t AsstAppendTask(void* h,const char* name,const char* params) {if(h==(void*)2)return 1;strncpy_s(task,sizeof(task),name,_TRUNCATE);return ++task_id;}
API uint8_t AsstStart(void* h) {
    char payload[1024];
    if(strcmp(task,"Slow")==0){running=1;return 1;}
    if(strcmp(task,"Bad")==0){snprintf(payload,sizeof(payload),"{\"taskid\":%d,\"taskchain\":\"%s\",\"detail\":\"explicit failure\"}",task_id,task);callback(10000,payload,context);}
    else if(strcmp(task,"Disconnect")==0){snprintf(payload,sizeof(payload),"{\"taskid\":%d,\"taskchain\":\"%s\",\"subtask\":\"ProcessTask\",\"details\":{\"task\":\"OfflineConfirm\"}}",task_id,task);callback(20001,payload,context);}
    else{snprintf(payload,sizeof(payload),"{\"taskid\":%d,\"taskchain\":\"%s\",\"arbitrary\":{\"preserved\":[1,2,3]}}",task_id,task);callback(10002,payload,context);}
    return 1;
}
API uint8_t AsstStop(void* h) {running=0;return 1;}
API uint8_t AsstRunning(void* h) {return (uint8_t)running;}
API uint8_t AsstProbeAlive(void) {return callback!=NULL;}

/* Local-only lifecycle fixture: accept one RPC, close without ACK, and exit. */
#define WIN32_LEAN_AND_MEAN
#include <winsock2.h>
#include <windows.h>
#include <stdio.h>
#include <wchar.h>
int wmain(int argc,wchar_t** argv) {
    if(argc!=2)return 2;
    WSADATA data;if(WSAStartup(MAKEWORD(2,2),&data)!=0)return 3;
    SOCKET listener=socket(AF_INET,SOCK_STREAM,IPPROTO_TCP);
    struct sockaddr_in address={0};address.sin_family=AF_INET;address.sin_addr.s_addr=htonl(INADDR_LOOPBACK);address.sin_port=0;
    if(bind(listener,(struct sockaddr*)&address,sizeof(address))!=0||listen(listener,1)!=0)return 4;
    int length=sizeof(address);if(getsockname(listener,(struct sockaddr*)&address,&length)!=0)return 5;
    FILE* output=_wfopen(argv[1],L"w");if(!output)return 6;fprintf(output,"%u",ntohs(address.sin_port));fclose(output);
    SOCKET client=accept(listener,NULL,NULL);if(client==INVALID_SOCKET)return 7;
    char buffer[4096];recv(client,buffer,sizeof(buffer),0);
    closesocket(client);closesocket(listener);WSACleanup();return 0;
}

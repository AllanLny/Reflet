#include "reflet/psn.hpp"

#if defined(__APPLE__)
#import <Foundation/Foundation.h>

#include <chrono>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <span>
#include <string_view>
#include <thread>
#include <utility>
#include <sys/socket.h>
#include <netdb.h>
#include <poll.h>
#include <netinet/in.h>
#include <unistd.h>
#include <dispatch/dispatch.h>
#import <os/log.h>

#include "reflet/config.hpp"
#include "reflet/crypto.hpp"
#include "reflet/discovery.hpp"
#include "reflet/psn_auth.hpp"
#include "reflet/psn_holepunch.hpp"
#include "reflet/psn_stream.hpp"
#include "reflet/psn_websocket.hpp"
#include "reflet/regist.hpp"

@interface RedirectCatcher : NSObject <NSURLSessionTaskDelegate>
@property(nonatomic, strong) NSString* location;
@end

@implementation RedirectCatcher

- (void)URLSession:(NSURLSession*)session
                          task:(NSURLSessionTask*)task
    willPerformHTTPRedirection:(NSHTTPURLResponse*)response
                    newRequest:(NSURLRequest*)request
             completionHandler:(void (^)(NSURLRequest*))completionHandler {
  (void)session;
  (void)task;
  (void)response;
  self.location = request.URL.absoluteString;
  completionHandler(nil);
}

@end




namespace {

const char* kClientId = "09515159-7237-4370-9b40-3806e67c0891";
const char* kBasicAuth =
    "MDk1MTUxNTktNzIzNy00MzcwLTliNDAtMzgwNmU2N2MwODkxOnVjUGprYTV0bnRCMktxc1A=";
const char* kRedirect = "com.scee.psxandroid.scecompcall://redirect";
const char* kScope = "psn:mobile.v2.core psn:clientapp";

const char* kRpBasicAuth =
    "YmE0OTVhMjQtODE4Yy00NzJiLWIxMmQtZmYyMzFjMWI1NzQ1Om12YWlaa1JzQXNJMUlCa1k=";
const char* kRpRedirect = "https://remoteplay.dl.playstation.net/remoteplay/redirect";
const char* kRpTokenUrl = "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/token";

struct Response {
  NSInteger status{0};
  NSData* body{nil};
  NSString* location{nil};
};



Response synchronousRequest(NSURLRequest* request, BOOL followRedirects) {
  (void)followRedirects;
  __block Response response;
  dispatch_semaphore_t semaphore = dispatch_semaphore_create(0);

  NSURLSessionConfiguration* configuration = [NSURLSessionConfiguration ephemeralSessionConfiguration];
  RedirectCatcher* catcher = [[RedirectCatcher alloc] init];
  NSURLSession* session = [NSURLSession sessionWithConfiguration:configuration
                                                       delegate:catcher
                                                  delegateQueue:nil];

  NSURLSessionDataTask* task = [session dataTaskWithRequest:request
                                          completionHandler:^(NSData* data,
                                                              NSURLResponse* urlResponse,
                                                              NSError* error) {
    if (error == nil) {
      if ([urlResponse isKindOfClass:[NSHTTPURLResponse class]]) {
        NSHTTPURLResponse* http = (NSHTTPURLResponse*)urlResponse;
        response.status = http.statusCode;
        NSString* location = http.allHeaderFields[@"Location"];
        if (location != nil) response.location = [location copy];
      }
      response.body = data;
    }
    dispatch_semaphore_signal(semaphore);
  }];
  [task resume];
  dispatch_semaphore_wait(semaphore, dispatch_time(DISPATCH_TIME_NOW, 20 * NSEC_PER_SEC));
  [session finishTasksAndInvalidate];
  if (response.location == nil && catcher.location != nil) response.location = catcher.location;
  return response;
}

static NSString* psn_uuid(void) {
  return [[[NSUUID UUID] UUIDString] lowercaseString];
}

static NSData* psn_random_data(NSUInteger length) {
  NSMutableData* data = [NSMutableData dataWithLength:length];
  arc4random_buf(data.mutableBytes, length);
  return data;
}

static NSString* psn_base64(NSData* data) {
  return [data base64EncodedStringWithOptions:0];
}

static NSString* const kPsnUserAgent = @"RpNetHttpUtilImpl";

static BOOL psn_json_request(NSString* method, NSString* urlString, NSString* bearer,
                             NSData* body, NSInteger* out_status, id* out_json,
                             NSString** out_error, NSString** out_body = NULL,
                             NSArray<NSString*>* extra_headers = nil,
                             BOOL quiet = NO) {
  NSMutableURLRequest* request =
      [NSMutableURLRequest requestWithURL:[NSURL URLWithString:urlString]];
  request.HTTPMethod = method;
  [request setValue:[NSString stringWithFormat:@"Bearer %@", bearer]
      forHTTPHeaderField:@"Authorization"];
  [request setValue:@"application/json; charset=utf-8" forHTTPHeaderField:@"Content-Type"];
  [request setValue:kPsnUserAgent forHTTPHeaderField:@"User-Agent"];
  for (NSString* header in extra_headers) {
    NSRange colon = [header rangeOfString:@":"];
    if (colon.location == NSNotFound) continue;
    NSString* name = [header substringToIndex:colon.location];
    NSString* value = [header substringFromIndex:colon.location + 1];
    while (value.length > 0 && [value hasPrefix:@" "]) value = [value substringFromIndex:1];
    [request setValue:value forHTTPHeaderField:name];
  }
  request.timeoutInterval = 15;
  if (body != nil) request.HTTPBody = body;

  Response response = synchronousRequest(request, NO);
  if (out_status) *out_status = response.status;
  if (out_body && response.body.length > 0) {
    NSString* text = [[NSString alloc] initWithData:response.body encoding:NSUTF8StringEncoding];
    if (text.length > 300) text = [text substringToIndex:300];
    *out_body = text;
  }
  if (out_json && response.body.length > 0) {
    *out_json = [NSJSONSerialization JSONObjectWithData:response.body options:0 error:nil];
  }
  if (response.status < 200 || response.status >= 300) {
    NSString* bodyText = nil;
    if (response.body.length > 0) {
      bodyText = [[NSString alloc] initWithData:response.body encoding:NSUTF8StringEncoding];
      if (!quiet) NSLog(@"psn: HTTP %ld body=%@", (long)response.status, bodyText ?: @"");
    }
    if (out_error) {
      NSString* detail = @"";
      if (bodyText.length > 0) {
        id parsed = [NSJSONSerialization
            JSONObjectWithData:response.body options:0 error:nil];
        if ([parsed isKindOfClass:[NSDictionary class]]) {
          id error = ((NSDictionary*)parsed)[@"error"];
          if ([error isKindOfClass:[NSDictionary class]]) {
            id code = ((NSDictionary*)error)[@"code"];
            id message = ((NSDictionary*)error)[@"message"];
            detail = [NSString stringWithFormat:@" code=%@ %@", code ?: @"",
                                               message ?: @""];
          }
        }
        if (detail.length == 0) {
          NSString* snippet = bodyText.length > 160
                                  ? [bodyText substringToIndex:160]
                                  : bodyText;
          detail = [@" " stringByAppendingString:snippet];
        }
      }
      *out_error = [NSString stringWithFormat:@"HTTP %ld%@", (long)response.status, detail];
    }
    return NO;
  }
  return YES;
}


NSString* formEncode(NSString* value) {
  NSCharacterSet* allowed = [NSCharacterSet characterSetWithCharactersInString:
      @"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~"];
  return [value stringByAddingPercentEncodingWithAllowedCharacters:allowed];
}

}  // namespace
#endif

namespace reflet {

Result<PsnSession> psn_login(const std::string& npsso) {
#if !defined(__APPLE__)
  (void)npsso;
  return Error{ErrorCode::unavailable, "PSN login is only implemented on macOS"};
#else
  @autoreleasepool {
    @try {
    if (npsso.empty()) return Error{ErrorCode::invalid_argument, "NPSSO token is empty"};

    NSString* npssoString = [NSString stringWithUTF8String:npsso.c_str()];

    NSString* authorizeUrl = [NSString stringWithFormat:
        @"https://ca.account.sony.com/api/authz/v3/oauth/authorize"
         "?access_type=offline&client_id=%s&redirect_uri=%@&response_type=code&scope=%@",
        kClientId, formEncode([NSString stringWithUTF8String:kRedirect]),
        formEncode([NSString stringWithUTF8String:kScope])];
    NSMutableURLRequest* authorize =
        [NSMutableURLRequest requestWithURL:[NSURL URLWithString:authorizeUrl]];
    [authorize setValue:[NSString stringWithFormat:@"npsso=%@", npssoString]
     forHTTPHeaderField:@"Cookie"];
    [authorize setValue:@"Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) "
                         @"AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36"
     forHTTPHeaderField:@"User-Agent"];
    [authorize setValue:@"application/json" forHTTPHeaderField:@"Accept"];

    Response authorizeResponse = synchronousRequest(authorize, NO);
    NSString* location = authorizeResponse.location;
    if (location == nil) {
      if (authorizeResponse.status == 200 || authorizeResponse.status == 400) {
        return Error{ErrorCode::protocol,
                     "NPSSO token rejected by Sony (401/200). Sign in again on "
                     "playstation.com puis copie un nouveau npsso"};
      }
      return Error{ErrorCode::protocol,
                   "Sony did not return an OAuth redirect (HTTP " +
                       std::to_string(static_cast<long>(authorizeResponse.status)) + ")"};
    }
    NSURLComponents* components = [NSURLComponents componentsWithString:location];
    if (![components.scheme isEqualToString:@"com.scee.psxandroid.scecompcall"]) {
      return Error{ErrorCode::protocol,
                   "NPSSO token rejected by Sony (redirect to the sign-in page). "
                   "Sign in at playstation.com and copy a new npsso"};
    }
    NSLog(@"psn: OAuth redirect received");
    NSString* code = nil;
    for (NSURLQueryItem* item in components.queryItems) {
      if ([item.name isEqualToString:@"code"]) code = item.value;
    }
    if (code == nil || code.length == 0) {
      return Error{ErrorCode::protocol, "Sony did not return an OAuth code"};
    }

    NSString* tokenUrl = @"https://ca.account.sony.com/api/authz/v3/oauth/token";
    NSMutableURLRequest* token =
        [NSMutableURLRequest requestWithURL:[NSURL URLWithString:tokenUrl]];
    [token setHTTPMethod:@"POST"];
    [token setValue:[NSString stringWithFormat:@"Basic %s", kBasicAuth]
     forHTTPHeaderField:@"Authorization"];
    [token setValue:@"application/x-www-form-urlencoded" forHTTPHeaderField:@"Content-Type"];
    [token setValue:@"Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) "
                     @"AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36"
     forHTTPHeaderField:@"User-Agent"];
    [token setValue:@"application/json" forHTTPHeaderField:@"Accept"];
    NSString* body = [NSString stringWithFormat:
        @"grant_type=authorization_code&code=%@&scope=%@&redirect_uri=%@&token_format=jwt",
        formEncode(code), formEncode([NSString stringWithUTF8String:kScope]),
        formEncode([NSString stringWithUTF8String:kRedirect])];
    [token setHTTPBody:[body dataUsingEncoding:NSUTF8StringEncoding]];

    Response tokenResponse = synchronousRequest(token, YES);
    if (tokenResponse.body == nil || tokenResponse.status != 200) {
      return Error{ErrorCode::protocol,
                   "OAuth exchange refused (HTTP " +
                       std::to_string(static_cast<long>(tokenResponse.status)) +
                       ") : NPSSO token invalid or expired"};
    }

    id tokenJson = [NSJSONSerialization JSONObjectWithData:tokenResponse.body options:0 error:nil];
    if (![tokenJson isKindOfClass:[NSDictionary class]]) {
      return Error{ErrorCode::protocol, "unexpected PSN OAuth response (not a JSON object)"};
    }
    id accessToken = ((NSDictionary*)tokenJson)[@"access_token"];
    if (![accessToken isKindOfClass:[NSString class]] || [accessToken length] == 0) {
      return Error{ErrorCode::protocol, "PSN token response has no access_token"};
    }

    NSLog(@"psn: OAuth token obtained");
    PsnSession session;
    session.access_token = ((NSString*)accessToken).UTF8String ?: "";
    NSArray* parts = [accessToken componentsSeparatedByString:@"."];
    if (parts.count >= 2) {
      NSString* payload = parts[1];
      payload = [payload stringByReplacingOccurrencesOfString:@"-" withString:@"+"];
      payload = [payload stringByReplacingOccurrencesOfString:@"_" withString:@"/"];
      while (payload.length % 4 != 0) payload = [payload stringByAppendingString:@"="];
      NSData* payloadData = [[NSData alloc] initWithBase64EncodedString:payload options:0];
      if (payloadData != nil) {
        id claims = [NSJSONSerialization JSONObjectWithData:payloadData options:0 error:nil];
        id account = [claims isKindOfClass:[NSDictionary class]]
                         ? ((NSDictionary*)claims)[@"account_id"]
                         : nil;
        unsigned long long value = 0;
        if ([account isKindOfClass:[NSNumber class]]) {
          value = [account unsignedLongLongValue];
        } else if ([account isKindOfClass:[NSString class]]) {
          value = strtoull(((NSString*)account).UTF8String, nullptr, 10);
        }
        if (value != 0) {
          session.account_id_base64 = account_id_base64_from_uint64(value);
          session.account_id_decimal =
              ([account isKindOfClass:[NSString class]]
                   ? std::string(((NSString*)account).UTF8String ?: "")
                   : std::to_string(value));
        }
      }
    }

    NSString* devicesUrl = [NSString stringWithFormat:
        @"https://web.np.playstation.com/api/cloudAssistedNavigation/v2/users/me/clients"
         "?platform=PS5&includeFields=device&limit=10&offset=0"];
    NSMutableURLRequest* devices =
        [NSMutableURLRequest requestWithURL:[NSURL URLWithString:devicesUrl]];
    [devices setValue:[NSString stringWithFormat:@"Bearer %@", accessToken]
     forHTTPHeaderField:@"Authorization"];
    [devices setValue:@"jp" forHTTPHeaderField:@"Accept-Language"];

    Response devicesResponse = synchronousRequest(devices, YES);
    if (devicesResponse.body == nil || devicesResponse.status != 200) {
      return Error{ErrorCode::protocol,
                   "PSN device list failed (HTTP " +
                       std::to_string(static_cast<long>(devicesResponse.status)) + ")"};
    }

    id devicesJson =
        [NSJSONSerialization JSONObjectWithData:devicesResponse.body options:0 error:nil];
    id clients = [devicesJson isKindOfClass:[NSDictionary class]]
                     ? ((NSDictionary*)devicesJson)[@"clients"]
                     : nil;
    if (![clients isKindOfClass:[NSArray class]]) {
      return Error{ErrorCode::protocol, "PSN device list has no clients"};
    }

    NSLog(@"psn: %lu client(s)", (unsigned long)[clients count]);
    auto& consoles = session.consoles;
    for (id clientObject in (NSArray*)clients) {
      if (![clientObject isKindOfClass:[NSDictionary class]]) continue;
      NSDictionary* client = (NSDictionary*)clientObject;
      PsnConsole console;
      id duid = client[@"duid"];
      if ([duid isKindOfClass:[NSString class]]) console.duid = ((NSString*)duid).UTF8String;
      id deviceObject = client[@"device"];
      if ([deviceObject isKindOfClass:[NSDictionary class]]) {
        NSDictionary* device = (NSDictionary*)deviceObject;
        id name = device[@"name"];
        if ([name isKindOfClass:[NSString class]]) console.name = ((NSString*)name).UTF8String;
        id features = device[@"enabledFeatures"];
        if ([features isKindOfClass:[NSArray class]]) {
          for (id feature in (NSArray*)features) {
            NSString* featureName = nil;
            if ([feature isKindOfClass:[NSString class]]) {
              featureName = (NSString*)feature;
            } else if ([feature isKindOfClass:[NSDictionary class]]) {
              id value = ((NSDictionary*)feature)[@"feature"];
              if (![value isKindOfClass:[NSString class]]) {
                value = ((NSDictionary*)feature)[@"name"];
              }
              if ([value isKindOfClass:[NSString class]]) featureName = (NSString*)value;
            }
            if ([featureName isEqualToString:@"remotePlay"]) {
              console.remote_play_enabled = true;
            }
          }
        }
      }
      if (!console.name.empty() || !console.duid.empty()) consoles.push_back(std::move(console));
    }
    return session;
    } @catch (NSException* exception) {
      NSString* reason = exception.reason ?: @"unknown";
      return Error{ErrorCode::protocol,
                   std::string("exception PSN: ") + (reason.UTF8String ?: "")};
    }
  }
#endif
}


Result<PsnSession> psn_refresh(const std::string& refresh_token) {
#if !defined(__APPLE__)
  (void)refresh_token;
  return Error{ErrorCode::unavailable, "PSN login is only implemented on macOS"};
#else
  @autoreleasepool {
    @try {
      if (refresh_token.empty()) {
        return Error{ErrorCode::invalid_argument, "empty refresh token"};
      }
      NSString* body = [NSString stringWithFormat:
          @"grant_type=refresh_token&refresh_token=%@&scope=%@&redirect_uri=%@",
          formEncode([NSString stringWithUTF8String:refresh_token.c_str()]),
          formEncode([NSString stringWithUTF8String:psn_holepunch_scope().c_str()]),
          formEncode([NSString stringWithUTF8String:kRpRedirect])];
      NSMutableURLRequest* tokenRequest = [NSMutableURLRequest
          requestWithURL:[NSURL URLWithString:[NSString stringWithUTF8String:kRpTokenUrl]]];
      tokenRequest.HTTPMethod = @"POST";
      [tokenRequest setValue:[NSString stringWithFormat:@"Basic %s", kRpBasicAuth]
          forHTTPHeaderField:@"Authorization"];
      [tokenRequest setValue:@"application/x-www-form-urlencoded"
          forHTTPHeaderField:@"Content-Type"];
      tokenRequest.HTTPBody = [body dataUsingEncoding:NSUTF8StringEncoding];
      tokenRequest.timeoutInterval = 20;

      Response tokenResponse = synchronousRequest(tokenRequest, NO);
      id tokenJson = tokenResponse.body.length > 0
                         ? [NSJSONSerialization JSONObjectWithData:tokenResponse.body
                                                           options:0
                                                             error:nil]
                         : nil;
      id accessValue = [tokenJson isKindOfClass:[NSDictionary class]]
                           ? ((NSDictionary*)tokenJson)[@"access_token"]
                           : nil;
      if (![accessValue isKindOfClass:[NSString class]] ||
          ((NSString*)accessValue).length == 0) {
        return Error{ErrorCode::protocol,
                     "PSN refresh refused (HTTP " +
                         std::to_string(static_cast<long>(tokenResponse.status)) + ")"};
      }
      NSString* accessToken = (NSString*)accessValue;

      NSString* accountUrl = [NSString stringWithFormat:@"%s/%@", kRpTokenUrl, accessToken];
      NSMutableURLRequest* accountRequest =
          [NSMutableURLRequest requestWithURL:[NSURL URLWithString:accountUrl]];
      [accountRequest setValue:[NSString stringWithFormat:@"Basic %s", kRpBasicAuth]
          forHTTPHeaderField:@"Authorization"];
      accountRequest.timeoutInterval = 20;
      Response accountResponse = synchronousRequest(accountRequest, NO);
      id accountJson = accountResponse.body.length > 0
                           ? [NSJSONSerialization JSONObjectWithData:accountResponse.body
                                                             options:0
                                                               error:nil]
                           : nil;
      id userId = [accountJson isKindOfClass:[NSDictionary class]]
                      ? ((NSDictionary*)accountJson)[@"user_id"]
                      : nil;
      if (![userId isKindOfClass:[NSString class]]) {
        return Error{ErrorCode::protocol, "account-id PSN introuvable"};
      }

      PsnSession session;
      session.access_token = accessToken.UTF8String ?: "";
      id rotatedValue = tokenJson[@"refresh_token"];
      session.refresh_token = [rotatedValue isKindOfClass:[NSString class]]
                                  ? (((NSString*)rotatedValue).UTF8String ?: refresh_token)
                                  : refresh_token;
      session.account_id_decimal = ((NSString*)userId).UTF8String ?: "";
      session.account_id_base64 = account_id_base64_from_uint64(
          strtoull(session.account_id_decimal.c_str(), nullptr, 10));

      NSString* devicesUrl =
          @"https://web.np.playstation.com/api/cloudAssistedNavigation/v2/users/me/clients"
           "?platform=PS5&includeFields=device&limit=10&offset=0";
      NSMutableURLRequest* devices =
          [NSMutableURLRequest requestWithURL:[NSURL URLWithString:devicesUrl]];
      [devices setValue:[NSString stringWithFormat:@"Bearer %@", accessToken]
          forHTTPHeaderField:@"Authorization"];
      [devices setValue:@"RpNetHttpUtilImpl" forHTTPHeaderField:@"User-Agent"];
      devices.timeoutInterval = 15;
      Response devicesResponse = synchronousRequest(devices, NO);
      id devicesJson = devicesResponse.body.length > 0
                           ? [NSJSONSerialization JSONObjectWithData:devicesResponse.body
                                                             options:0
                                                               error:nil]
                           : nil;
      id clients = [devicesJson isKindOfClass:[NSDictionary class]]
                       ? ((NSDictionary*)devicesJson)[@"clients"]
                       : nil;
      if ([clients isKindOfClass:[NSArray class]]) {
        for (id clientObject in (NSArray*)clients) {
          if (![clientObject isKindOfClass:[NSDictionary class]]) continue;
          NSDictionary* client = (NSDictionary*)clientObject;
          if (std::getenv("REFLET_PSN_DEBUG") != nullptr) {
            NSLog(@"psn: raw client=%@", client);
          }
          PsnConsole console;
          id consoleDuid = client[@"duid"];
          if ([consoleDuid isKindOfClass:[NSString class]]) {
            console.duid = ((NSString*)consoleDuid).UTF8String;
          }
          id device = client[@"device"];
          if ([device isKindOfClass:[NSDictionary class]]) {
            id name = ((NSDictionary*)device)[@"name"];
            if ([name isKindOfClass:[NSString class]]) {
              console.name = ((NSString*)name).UTF8String;
            }
          }
          if (!console.duid.empty() || !console.name.empty()) {
            session.consoles.push_back(std::move(console));
          }
        }
      }
      NSLog(@"psn: session restored via refresh (%lu console(s))",
            (unsigned long)session.consoles.size());
      return session;
    } @catch (NSException* exception) {
      NSString* reason = exception.reason ?: @"unknown";
      return Error{ErrorCode::protocol,
                   std::string("exception PSN: ") + (reason.UTF8String ?: "")};
    }
  }
#endif
}

std::string psn_send_command(const std::string& bearer, const std::string& console_duid,
                              const std::string& account_id_decimal,
                              const std::string& session_id, const std::string& data1_b64,
                              const std::string& data2_b64) {
  const unsigned long long accountValue = strtoull(account_id_decimal.c_str(), nullptr, 10);
  NSDictionary* initial = @{
    @"accountId" : @(accountValue),
    @"roomId" : @0,
    @"sessionId" : [NSString stringWithUTF8String:session_id.c_str()],
    @"clientType" : @"Windows",
    @"data1" : [NSString stringWithUTF8String:data1_b64.c_str()],
    @"data2" : [NSString stringWithUTF8String:data2_b64.c_str()]
  };
  NSData* initialData = [NSJSONSerialization dataWithJSONObject:initial options:0 error:nil];
  NSString* initialString = [[NSString alloc] initWithData:initialData
                                                  encoding:NSUTF8StringEncoding];
  NSDictionary* envelope = @{
    @"commandDetail" : @{
      @"commandType" : @"remotePlay",
      @"duid" : [NSString stringWithUTF8String:console_duid.c_str()],
      @"messageDestination" : @"SQS",
      @"parameters" : @{@"initialParams" : initialString},
      @"platform" : @"PS5"
    }
  };
  NSData* envelopeBody = [NSJSONSerialization dataWithJSONObject:envelope options:0 error:nil];
  if (std::getenv("REFLET_PSN_DEBUG") != nullptr) {
    NSLog(@"psn: command body=%@",
          [[NSString alloc] initWithData:envelopeBody encoding:NSUTF8StringEncoding]);
  }
  NSInteger status = 0;
  id json = nil;
  NSString* commandError = nil;
  BOOL ok = psn_json_request(@"POST",
                             @"https://web.np.playstation.com/api/"
                              "cloudAssistedNavigation/v2/users/me/commands",
                             [NSString stringWithUTF8String:bearer.c_str()], envelopeBody,
                             &status, &json, &commandError);
  if (!ok) return std::string(commandError.UTF8String ?: "error");
  NSString* response = json ? [json description] : @"";
  if (response.length > 400) response = [response substringToIndex:400];
  NSLog(@"psn: remote play command HTTP %ld response=%@", (long)status, response);
  return std::string();
}

struct PsnCandidate {
  std::string type;
  std::string addr;
  std::string mapped_addr;
  int port{0};
  int mapped_port{0};
};

struct PsnSessionMessage {
  std::string action;
  int req_id{0};
  int error{0};
  bool has_conn_request{false};
  unsigned int sid{0};
  unsigned int peer_sid{0};
  std::string skey;
  std::string local_hashed_id;
  std::vector<PsnCandidate> candidates;
};

bool psn_parse_session_message(const std::string& payload, PsnSessionMessage& out) {
  const std::string marker = "body=";
  const std::size_t position = payload.find(marker);
  if (position == std::string::npos) return false;
  std::string body_text = payload.substr(position + marker.size());
  body_text = reflet::repair_psn_session_body(std::move(body_text));
  NSData* data = [NSData dataWithBytes:body_text.data() length:body_text.size()];
  id json = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
  if (![json isKindOfClass:[NSDictionary class]]) return false;
  NSDictionary* root = (NSDictionary*)json;
  id action = root[@"action"];
  if (![action isKindOfClass:[NSString class]]) return false;
  out.action = ((NSString*)action).UTF8String;
  id reqId = root[@"reqId"];
  if ([reqId isKindOfClass:[NSNumber class]]) out.req_id = [reqId intValue];
  id error = root[@"error"];
  if ([error isKindOfClass:[NSNumber class]]) out.error = [error intValue];
  id conn = root[@"connRequest"];
  if (![conn isKindOfClass:[NSDictionary class]]) return true;
  out.has_conn_request = true;
  NSDictionary* request = (NSDictionary*)conn;
  id sid = request[@"sid"];
  if ([sid isKindOfClass:[NSNumber class]]) out.sid = [sid unsignedIntValue];
  id peerSid = request[@"peerSid"];
  if ([peerSid isKindOfClass:[NSNumber class]]) out.peer_sid = [peerSid unsignedIntValue];
  id skey = request[@"skey"];
  if ([skey isKindOfClass:[NSString class]]) out.skey = ((NSString*)skey).UTF8String;
  id hashed = request[@"localHashedId"];
  if ([hashed isKindOfClass:[NSString class]]) out.local_hashed_id = ((NSString*)hashed).UTF8String;
  id candidates = request[@"candidate"];
  if ([candidates isKindOfClass:[NSArray class]]) {
    for (id entry in (NSArray*)candidates) {
      if (![entry isKindOfClass:[NSDictionary class]]) continue;
      NSDictionary* candidate = (NSDictionary*)entry;
      PsnCandidate parsed;
      id type = candidate[@"type"];
      if ([type isKindOfClass:[NSString class]]) parsed.type = ((NSString*)type).UTF8String;
      id addr = candidate[@"addr"];
      if ([addr isKindOfClass:[NSString class]]) parsed.addr = ((NSString*)addr).UTF8String;
      id mappedAddr = candidate[@"mappedAddr"];
      if ([mappedAddr isKindOfClass:[NSString class]]) {
        parsed.mapped_addr = ((NSString*)mappedAddr).UTF8String;
      }
      id port = candidate[@"port"];
      if ([port isKindOfClass:[NSNumber class]]) parsed.port = [port intValue];
      id mappedPort = candidate[@"mappedPort"];
      if ([mappedPort isKindOfClass:[NSNumber class]]) {
        parsed.mapped_port = [mappedPort intValue];
      }
      out.candidates.push_back(std::move(parsed));
    }
  }
  return true;
}

struct PsnHolepunchState {
  reflet::UdpSocket socket;
  std::string local_ip;
  std::uint16_t local_port{0};
  std::string public_ip;
  std::uint16_t public_port{0};
  bool have_stun{false};
  std::uint16_t sid_local{0};
  std::array<std::uint8_t, 20> hashed_local{};
  unsigned int next_req_id{0};
  std::string account_id_decimal;
  std::string console_duid;
  std::string session_id;
  std::string bearer;
  std::vector<reflet::PunchCandidate> local_candidates;
};

std::string psn_json_escape(std::string_view value) {
  std::string out;
  for (char c : value) {
    if (c == '"' || c == '\\') out.push_back('\\');
    out.push_back(c);
  }
  return out;
}

std::string psn_zero_skey() {
  const std::array<std::uint8_t, 16> zero{};
  return reflet::base64_encode(zero);
}

std::string psn_candidate_json(const reflet::PunchCandidate& candidate) {
  return "{\"type\":\"" + psn_json_escape(candidate.type) +
         "\",\"addr\":\"" + psn_json_escape(candidate.address) +
         "\",\"mappedAddr\":\"" + psn_json_escape(candidate.mapped_address) +
         "\",\"port\":" + std::to_string(candidate.port) +
         ",\"mappedPort\":" + std::to_string(candidate.mapped_port) + "}";
}

std::string psn_candidates_json(const std::vector<reflet::PunchCandidate>& candidates) {
  std::string out = "[";
  for (std::size_t i = 0; i < candidates.size(); ++i) {
    if (i != 0) out += ",";
    out += psn_candidate_json(candidates[i]);
  }
  out += "]";
  return out;
}

std::string psn_offer_body_with(const PsnHolepunchState& state,
                                const std::vector<reflet::PunchCandidate>& candidates,
                                unsigned int peer_sid, unsigned int req_id) {
  const std::string conn =
      "{\"sid\":" + std::to_string(state.sid_local) +
      ",\"peerSid\":" + std::to_string(peer_sid) +
      ",\"skey\":\"" + psn_zero_skey() + "\",\"natType\":2,\"candidate\":" +
      psn_candidates_json(candidates) +
      ",\"defaultRouteMacAddr\":\"\",\"localPeerAddr\":{\"accountId\":\"" +
      psn_json_escape(state.account_id_decimal) +
      "\",\"platform\":\"REMOTE_PLAY\"},\"localHashedId\":\"" +
      reflet::base64_encode(state.hashed_local) + "\"}";
  return "{\"action\":\"OFFER\",\"reqId\":" + std::to_string(req_id) +
         ",\"error\":0,\"connRequest\":" + conn + "}";
}

std::string psn_offer_body(const PsnHolepunchState& state, unsigned int peer_sid,
                           unsigned int req_id) {
  return psn_offer_body_with(state, state.local_candidates, peer_sid, req_id);
}

std::string psn_result_body(unsigned int req_id) {
  return "{\"action\":\"RESULT\",\"reqId\":" + std::to_string(req_id) +
         ",\"error\":0,\"connRequest\":{}}";
}

std::string psn_accept_body(const PsnHolepunchState& state, unsigned int peer_sid,
                            unsigned int req_id,
                            const reflet::PunchCandidate& selected) {
  const std::string conn =
      "{\"sid\":" + std::to_string(state.sid_local) +
      ",\"peerSid\":" + std::to_string(peer_sid) +
      ",\"skey\":\"" + psn_zero_skey() + "\",\"natType\":0,\"candidate\":[" +
      psn_candidate_json(selected) +
      "],\"defaultRouteMacAddr\":\"\",\"localPeerAddr\":{\"accountId\":\"" +
      psn_json_escape(state.account_id_decimal) +
      "\",\"platform\":\"REMOTE_PLAY\"},\"localHashedId\":\"\"}";
  return "{\"action\":\"ACCEPT\",\"reqId\":" + std::to_string(req_id) +
         ",\"error\":0,\"connRequest\":" + conn + "}";
}

std::string psn_send_session_body(const PsnHolepunchState& state,
                                  const std::string& body) {
  const std::string payload = "ver=1.0, type=text, body=" + body;
  const unsigned long long account_value =
      strtoull(state.account_id_decimal.c_str(), nullptr, 10);
  NSDictionary* envelope = @{
    @"channel" : @"remote_play:1",
    @"payload" : [NSString stringWithUTF8String:payload.c_str()],
    @"to" : @[ @{
      @"accountId" : [NSString stringWithFormat:@"%llu", account_value],
      @"deviceUniqueId" : [NSString stringWithUTF8String:state.console_duid.c_str()],
      @"platform" : @"PS5"
    } ]
  };
  NSData* envelope_body =
      [NSJSONSerialization dataWithJSONObject:envelope options:0 error:nil];
  if (std::getenv("REFLET_PSN_DEBUG") != nullptr) {
    NSLog(@"psn: sessionMessage body=%@",
          [[NSString alloc] initWithData:envelope_body encoding:NSUTF8StringEncoding]);
  }
  NSString* url = [NSString stringWithFormat:
      @"https://web.np.playstation.com/api/sessionManager/v1/remotePlaySessions/%@/"
       "sessionMessage",
      [NSString stringWithUTF8String:state.session_id.c_str()]];
  NSInteger status = 0;
  id json = nil;
  NSString* http_error = nil;
  if (!psn_json_request(@"POST", url,
                        [NSString stringWithUTF8String:state.bearer.c_str()],
                        envelope_body, &status, &json, &http_error)) {
    return std::string(http_error.UTF8String ?: "PSN sessionMessage error");
  }
  NSString* description = json != nil ? [json description] : @"";
  std::string response_text = description.UTF8String ?: "";
  if (response_text.size() > 300) response_text.resize(300);
  NSLog(@"psn: sessionMessage HTTP %ld response=%s", (long)status, response_text.c_str());
  return std::string();
}

bool psn_prepare_holepunch(PsnHolepunchState& state, std::string& error) {
  auto opened = state.socket.open_local(0);
  if (!opened) {
    error = opened.error().message;
    return false;
  }
  state.local_port = state.socket.local_port();
  if (state.local_port == 0) {
    error = "port UDP local indisponible";
    return false;
  }
  for (const auto& candidate : reflet::local_ipv4_addresses()) {
    std::string address = candidate;
    const std::size_t slash = address.find('/');
    if (slash != std::string::npos) address.resize(slash);
    if (address.empty() || address.rfind("127.", 0) == 0) continue;
    state.local_ip = address;
    break;
  }
  if (state.local_ip.empty()) state.local_ip = "127.0.0.1";

  state.have_stun =
      reflet::stun_public_endpoint(state.socket, state.public_ip, state.public_port);
  if (!state.have_stun) {
    state.public_ip.clear();
    state.public_port = 0;
  }

  do {
    state.sid_local = static_cast<std::uint16_t>(arc4random() & 0xffff);
  } while (state.sid_local == 0);
  arc4random_buf(state.hashed_local.data(), state.hashed_local.size());
  state.local_candidates.clear();
  if (state.have_stun) {
    state.local_candidates.push_back(
        {"STUN", state.public_ip, "0.0.0.0", state.public_port, 0});
    state.local_candidates.push_back(
        {"STATIC", state.public_ip, "0.0.0.0", state.public_port, 0});
  }
  state.local_candidates.push_back(
      {"LOCAL", state.local_ip, "0.0.0.0", state.local_port, 0});
  return true;
}

reflet::PunchPacket psn_punch_packet(
    const PsnHolepunchState& state,
    const std::array<std::uint8_t, 20>& console_hashed, std::uint16_t console_sid) {
  reflet::PunchPacket packet;
  packet.hashed_local = state.hashed_local;
  packet.hashed_console = console_hashed;
  packet.sid_local = state.sid_local;
  packet.sid_console = console_sid;
  arc4random_buf(packet.request_id.data(), packet.request_id.size());
  return packet;
}

reflet::PunchCandidate psn_selected_candidate(
    const PsnHolepunchState& state, const reflet::PunchOutcome& outcome) {
  reflet::PunchCandidate selected = outcome.candidate;
  if (outcome.local || !state.have_stun) {
    selected.mapped_address = state.local_ip;
    selected.mapped_port = state.local_port;
  } else {
    selected.mapped_address = state.public_ip;
    selected.mapped_port = state.public_port;
  }
  return selected;
}

std::string psn_session_message_summary(const std::string& payload) {
  PsnSessionMessage parsed;
  if (!psn_parse_session_message(payload, parsed)) return "invalid";
  std::string summary = parsed.action + " reqId=" + std::to_string(parsed.req_id) +
                        " error=" + std::to_string(parsed.error) +
                        " candidates=" + std::to_string(parsed.candidates.size());
  if (parsed.has_conn_request) {
    summary += " sid=" + std::to_string(parsed.sid) +
               " peerSid=" + std::to_string(parsed.peer_sid);
  }
  return summary;
}

#if defined(__APPLE__)
namespace {

// PSN device ids come back in either case depending on the endpoint.
bool psn_same_duid(const std::string& left, const std::string& right) {
  if (left.empty() || right.empty() || left.size() != right.size()) return false;
  for (std::size_t i = 0; i < left.size(); ++i) {
    char a = left[i];
    char b = right[i];
    if (a >= 'A' && a <= 'Z') a = static_cast<char>(a - 'A' + 'a');
    if (b >= 'A' && b <= 'Z') b = static_cast<char>(b - 'A' + 'a');
    if (a != b) return false;
  }
  return true;
}

// What one GET on the PSN session view told us. The exact JSON shape of
// remotePlaySessions?view=v1.0 is not documented (and is unverified on a real
// console), so the members/customData1/push address are found by walking the
// tree instead of assuming one fixed layout.
struct PsnSessionView {
  bool fetched{false};
  std::size_t member_count{0};
  bool self_joined{false};
  bool console_joined{false};
  std::string console_custom_data1;  // 32 hex chars published by the console
  std::string member_custom_data1;   // same value on a member whose duid differs
  std::string session_custom_data1;  // same value seen outside the member object
  std::string push_fqdn;             // push endpoint, if the view exposes one
  std::string error;                 // why fetched is false (logged once by the caller)
  std::vector<std::string> shape;    // "<path>=<keys>" lines, values never logged
};

struct PsnViewScan {
  const std::string* self_duid{nullptr};
  const std::string* console_duid{nullptr};
  PsnSessionView* view{nullptr};
};

void psn_scan_view_object(id node, int depth, const std::string& path, PsnViewScan& scan) {
  if (node == nil || scan.view == nullptr || depth > 8) return;
  if ([node isKindOfClass:[NSArray class]]) {
    NSArray* array = (NSArray*)node;
    for (NSUInteger index = 0; index < array.count && index < 32; ++index) {
      psn_scan_view_object(array[index], depth + 1,
                           path + "[" + std::to_string(index) + "]", scan);
    }
    return;
  }
  if (![node isKindOfClass:[NSDictionary class]]) return;

  NSDictionary* dict = (NSDictionary*)node;
  if (scan.view->shape.size() < 6) {
    std::string keys;
    for (id key in dict) {
      if (![key isKindOfClass:[NSString class]]) continue;
      if (keys.size() > 240) break;
      if (!keys.empty()) keys += ",";
      keys += ((NSString*)key).UTF8String ?: "";
    }
    scan.view->shape.push_back(path + "=" + keys);
  }

  id duid_value = dict[@"deviceUniqueId"];
  const std::string duid = [duid_value isKindOfClass:[NSString class]]
                               ? std::string(((NSString*)duid_value).UTF8String ?: "")
                               : std::string();
  const bool member = !duid.empty();
  bool console_member = false;
  if (member) {
    ++scan.view->member_count;
    if (scan.self_duid != nullptr && psn_same_duid(duid, *scan.self_duid)) {
      scan.view->self_joined = true;
    }
    if (scan.console_duid != nullptr && psn_same_duid(duid, *scan.console_duid)) {
      console_member = true;
      scan.view->console_joined = true;
    }
  }

  id custom_value = dict[@"customData1"];
  if ([custom_value isKindOfClass:[NSString class]] && ((NSString*)custom_value).length > 0) {
    const std::string custom = ((NSString*)custom_value).UTF8String ?: "";
    if (console_member) {
      if (scan.view->console_custom_data1.empty()) scan.view->console_custom_data1 = custom;
    } else if (member) {
      if (scan.view->member_custom_data1.empty()) scan.view->member_custom_data1 = custom;
    } else if (scan.view->session_custom_data1.empty()) {
      scan.view->session_custom_data1 = custom;
    }
  }

  for (id key in dict) {
    if (![key isKindOfClass:[NSString class]]) continue;
    NSString* name = (NSString*)key;
    id value = dict[key];
    if ([value isKindOfClass:[NSString class]] && scan.view->push_fqdn.empty() &&
        [name.lowercaseString containsString:@"fqdn"]) {
      scan.view->push_fqdn = ((NSString*)value).UTF8String ?: "";
    }
    psn_scan_view_object(value, depth + 1, path + "." + (name.UTF8String ?: ""), scan);
  }
}

// Picks our session out of a single-session view or of the bulk listing.
id psn_select_session_object(id json, NSString* session_id) {
  if (![json isKindOfClass:[NSDictionary class]] || session_id.length == 0) return nil;
  NSDictionary* root = (NSDictionary*)json;
  id sessions = root[@"remotePlaySessions"];
  if ([sessions isKindOfClass:[NSArray class]]) {
    for (id entry in (NSArray*)sessions) {
      if (![entry isKindOfClass:[NSDictionary class]]) continue;
      id value = ((NSDictionary*)entry)[@"sessionId"];
      if ([value isKindOfClass:[NSString class]] && [value isEqualToString:session_id]) {
        return entry;
      }
    }
    return nil;
  }
  id single = root[@"session"];
  if ([single isKindOfClass:[NSDictionary class]]) {
    id value = ((NSDictionary*)single)[@"sessionId"];
    if (![value isKindOfClass:[NSString class]] || [value isEqualToString:session_id]) {
      return single;
    }
    return nil;
  }
  id value = root[@"sessionId"];
  if ([value isKindOfClass:[NSString class]] && ![value isEqualToString:session_id]) return nil;
  return root;
}

// Polls GET remotePlaySessions/{id}?view=v1.0 (bulk listing as fallback) and
// extracts what it exposes about the members. Never throws: a missing session or
// an HTTP error yields a view with fetched=false.
PsnSessionView psn_fetch_session_view(NSString* bearer, NSString* session_id,
                                      const std::string& self_duid,
                                      const std::string& console_duid, bool log_shape) {
  PsnSessionView view;
  if (session_id.length == 0) {
    view.error = "empty sessionId";
    return view;
  }
  NSString* url = [NSString stringWithFormat:
      @"https://web.np.playstation.com/api/sessionManager/v1/remotePlaySessions/%@?view=v1.0",
      session_id];
  NSInteger status = 0;
  id json = nil;
  NSString* error = nil;
  BOOL ok = psn_json_request(@"GET", url, bearer, nil, &status, &json, &error, NULL, nil, YES);
  if (!ok) {
    NSInteger bulk_status = 0;
    id bulk_json = nil;
    NSString* bulk_error = nil;
    ok = psn_json_request(@"GET",
                          @"https://web.np.playstation.com/api/sessionManager/v1/"
                           "remotePlaySessions?view=v1.0",
                          bearer, nil, &bulk_status, &bulk_json, &bulk_error, NULL, nil, YES);
    if (!ok) {
      view.error = "HTTP " + std::to_string(static_cast<long>(status)) + " " +
                   (error.UTF8String ?: "") + " / vue globale HTTP " +
                   std::to_string(static_cast<long>(bulk_status)) + " " +
                   (bulk_error.UTF8String ?: "");
      return view;
    }
    status = bulk_status;
    json = bulk_json;
  }
  id session = psn_select_session_object(json, session_id);
  if (session == nil) {
    view.error = "sessionId missing from the view (HTTP " +
                 std::to_string(static_cast<long>(status)) + ")";
    return view;
  }
  view.fetched = true;
  PsnViewScan scan;
  scan.self_duid = self_duid.empty() ? nullptr : &self_duid;
  scan.console_duid = console_duid.empty() ? nullptr : &console_duid;
  scan.view = &view;
  psn_scan_view_object(session, 0, "session", scan);
  if (log_shape) {
    for (const auto& line : view.shape) NSLog(@"psn: poll forme %s", line.c_str());
    NSLog(@"psn: poll session : %lu membre(s) self=%d console=%d customData1=%d fqdn=%d",
          (unsigned long)view.member_count, view.self_joined ? 1 : 0,
          view.console_joined ? 1 : 0,
          (view.console_custom_data1.empty() && view.member_custom_data1.empty() &&
           view.session_custom_data1.empty())
              ? 0
              : 1,
          view.push_fqdn.empty() ? 0 : 1);
  }
  return view;
}

// Secondary push-address fallback: some responses (session create, session view)
// may carry the push endpoint even when serveraddr answers HTTP 500.
NSString* psn_find_push_fqdn(id json) {
  if (json == nil) return nil;
  PsnSessionView view;
  PsnViewScan scan;
  scan.view = &view;
  psn_scan_view_object(json, 0, "root", scan);
  if (view.push_fqdn.empty()) return nil;
  return [NSString stringWithUTF8String:view.push_fqdn.c_str()];
}

}  // namespace
#endif

struct PsnSessionGuard {
  std::string access_token;
  std::string session_id;
  bool active{true};

  ~PsnSessionGuard() {
    if (active && !session_id.empty()) psn_delete_session(access_token, session_id);
  }

  void release() { active = false; }
};

Result<PsnRemotePlayData> psn_remote_play_data(const std::string& access_token,
                                               const std::string& account_id_decimal,
                                               const std::string& console_duid,
                                               const std::string& client_duid) {
#if !defined(__APPLE__)
  (void)access_token;
  (void)account_id_decimal;
  (void)console_duid;
  (void)client_duid;
  return Error{ErrorCode::unavailable, "PSN remote play is only implemented on macOS"};
#else
  @autoreleasepool {
    @try {
      if (access_token.empty()) {
        return Error{ErrorCode::invalid_argument, "missing PSN token: reconnect the account"};
      }
      if (console_duid.empty()) {
        return Error{ErrorCode::invalid_argument, "unknown console PSN ID"};
      }
      const std::string token_scope = psn_token_scope(access_token);
      if (!token_scope.empty()) {
        NSLog(@"psn: token scope=%s", token_scope.c_str());
      }
      if (!psn_token_has_holepunch_scopes(access_token)) {
        return Error{ErrorCode::protocol,
                     "PSN token without Remote Play scopes: reconnect the account "
                     "via “Open the Sony page”, then paste the redirect URL"};
      }
      AppConfig initial_config = load_config();
      if (!initial_config.psn_session_id.empty()) {
        NSLog(@"psn: deleting the previous PSN session");
        psn_delete_session(access_token, initial_config.psn_session_id);
      }
      NSString* bearer = [NSString stringWithUTF8String:access_token.c_str()];
      NSString* duid = [NSString stringWithUTF8String:console_duid.c_str()];
      NSString* clientDuid = client_duid.empty()
                                 ? @"me"
                                 : [NSString stringWithUTF8String:client_duid.c_str()];

      id json = nil;
      NSString* httpError = nil;
      NSInteger status = 0;

      // The push server address lookup is optional. Sony answers HTTP 500
      // (error 2102017) on this endpoint for hours; that must not abort before
      // the PSN session exists. On failure the wait loop polls the session view.
      NSString* fqdn = nil;
      NSString* serveraddrUrl =
          @"https://mobile-pushcl.np.communication.playstation.net/np/serveraddr"
           "?version=2.1&fields=keepAliveStatus&keepAliveStatusType=3";
      if (psn_json_request(@"GET", serveraddrUrl, bearer, nil, &status, &json, &httpError)) {
        id fqdnValue = [json isKindOfClass:[NSDictionary class]]
                           ? ((NSDictionary*)json)[@"fqdn"]
                           : nil;
        if ([fqdnValue isKindOfClass:[NSString class]] && ((NSString*)fqdnValue).length > 0) {
          fqdn = (NSString*)fqdnValue;
          NSLog(@"psn: push fqdn=%@", fqdn);
        } else {
          NSLog(@"psn: push serveraddr without fqdn (HTTP %ld): session poll", (long)status);
        }
      } else {
        NSLog(@"psn: push serveraddr unavailable (HTTP %ld %@): session poll",
              (long)status, httpError ?: @"");
        // Secondary attempt: only the keepAliveStatus fields differ from the
        // plain v2.1 query, which may not hit the failing code path.
        NSString* plainUrl =
            @"https://mobile-pushcl.np.communication.playstation.net/np/serveraddr"
             "?version=2.1";
        if (psn_json_request(@"GET", plainUrl, bearer, nil, &status, &json, &httpError)) {
          id retryValue = [json isKindOfClass:[NSDictionary class]]
                              ? ((NSDictionary*)json)[@"fqdn"]
                              : nil;
          if ([retryValue isKindOfClass:[NSString class]] &&
              ((NSString*)retryValue).length > 0) {
            fqdn = (NSString*)retryValue;
            NSLog(@"psn: push fqdn (requete simple)=%@", fqdn);
          } else {
            NSLog(@"psn: plain serveraddr without fqdn (HTTP %ld)", (long)status);
          }
        } else {
          NSLog(@"psn: push serveraddr simple indisponible (HTTP %ld %@)", (long)status,
                httpError ?: @"");
        }
      }

      PsnRemotePlayData result;
      NSData* data1 = psn_random_data(16);
      NSData* data2 = psn_random_data(16);
      std::memcpy(result.data1.data(), data1.bytes, 16);
      std::memcpy(result.data2.data(), data2.bytes, 16);
      NSString* pushContext = psn_uuid();

      // The websocket is optional: ws stays null when no push address is known
      // (or when the WS does not connect) and the wait loop falls back to HTTP.
      std::shared_ptr<reflet::PsnWebSocket> ws;
      std::vector<std::pair<std::string, std::string>> wsHeaders = {
          {"Authorization", "Bearer " + access_token},
          {"Sec-WebSocket-Protocol", "np-pushpacket"},
          {"User-Agent", "WebSocket++/0.8.2"},
          {"X-PSN-APP-TYPE", "REMOTE_PLAY"},
          {"X-PSN-APP-VER", "RemotePlay/1.0"},
          {"X-PSN-KEEP-ALIVE-STATUS-TYPE", "3"},
          {"X-PSN-OS-VER", "Windows/10.0"},
          {"X-PSN-PROTOCOL-VERSION", "2.1"},
          {"X-PSN-RECONNECTION", "false"}};
      auto open_push = [&](NSString* address) {
        if (address.length == 0) {
          NSLog(@"psn: WebSocket push ignored (missing address): session poll only");
          return;
        }
        auto connection = std::make_shared<reflet::PsnWebSocket>();
        std::string wsError;
        if (!connection->connect(std::string(address.UTF8String ?: ""), "/np/pushNotification",
                                 wsHeaders, wsError)) {
          NSLog(@"psn: PSN websocket unavailable (%s): session poll only",
                wsError.c_str());
          return;
        }
        ws = connection;
        NSLog(@"psn: PSN websocket connected (%@)", address);
      };
      auto close_push = [&]() {
        if (ws) ws->close();
      };
      open_push(fqdn);

      // Create a fresh holepunch session (the previous id, if any, was deleted above).
      NSDictionary* create = @{
        @"remotePlaySessions" : @[ @{
          @"members" : @[ @{
            @"accountId" : @"me",
            @"deviceUniqueId" : @"me",
            @"platform" : @"me",
            @"pushContexts" : @[ @{@"pushContextId" : pushContext} ]
          } ]
        } ]
      };
      NSData* createBody = [NSJSONSerialization dataWithJSONObject:create options:0 error:nil];
      if (std::getenv("REFLET_PSN_DEBUG") != nullptr) {
        NSLog(@"psn: create body=%@",
              [[NSString alloc] initWithData:createBody encoding:NSUTF8StringEncoding]);
      }
      NSString* createBodyText = nil;
      if (!psn_json_request(@"POST",
                            @"https://web.np.playstation.com/api/sessionManager/v1/"
                             "remotePlaySessions",
                            bearer, createBody, &status, &json, &httpError, &createBodyText)) {
        close_push();
        NSString* detail = createBodyText.length > 0 ? createBodyText : @"";
        return Error{ErrorCode::protocol,
                     "PSN session refusee (" +
                         std::string(httpError.UTF8String ?: "") +
                         (detail.length ? " : " + std::string(detail.UTF8String) : "") + ")"};
      }

      id sessions = [json isKindOfClass:[NSDictionary class]]
                        ? ((NSDictionary*)json)[@"remotePlaySessions"]
                        : nil;
      id firstSession = [sessions isKindOfClass:[NSArray class]] && [sessions count] > 0
                            ? ((NSArray*)sessions)[0]
                            : nil;
      id sessionIdValue = [firstSession isKindOfClass:[NSDictionary class]]
                              ? ((NSDictionary*)firstSession)[@"sessionId"]
                              : nil;
      if (![sessionIdValue isKindOfClass:[NSString class]] ||
          ((NSString*)sessionIdValue).length != 36) {
        close_push();
        return Error{ErrorCode::protocol,
                     "PSN session: sessionId missing from the creation response"};
      }
      NSString* sessionId = (NSString*)sessionIdValue;
      NSLog(@"psn: sessionId=%s client_duid=%.10s... console_duid=%.10s...",
            sessionId.UTF8String ?: "", client_duid.c_str(), console_duid.c_str());

      // Secondary push-address fallback: the session create response may expose
      // the push endpoint even when serveraddr answered HTTP 500.
      if (ws == nullptr) {
        NSString* pushedFqdn = psn_find_push_fqdn(json);
        if (pushedFqdn != nil) {
          NSLog(@"psn: push fqdn found in the creation response");
          open_push(pushedFqdn);
        }
      }
      NSLog(@"psn: wait mode=%s", ws ? "websocket push" : "poll HTTP seul");

      PsnSessionGuard session_guard;
      session_guard.access_token = access_token;
      session_guard.session_id = sessionId.UTF8String ?: "";
      {
        AppConfig config = load_config();
        config.psn_session_id = session_guard.session_id;
        save_config(config);
      }

      PsnHolepunchState holepunch;
      holepunch.session_id = sessionId.UTF8String ?: "";
      holepunch.console_duid = console_duid;
      holepunch.account_id_decimal = account_id_decimal;
      holepunch.bearer = access_token;
      std::string holepunchError;
      if (!psn_prepare_holepunch(holepunch, holepunchError)) {
        close_push();
        return Error{ErrorCode::protocol, "PSN holepunch : " + holepunchError};
      }
      NSLog(@"psn: holepunch local %s:%u, stun %s:%u", holepunch.local_ip.c_str(),
            holepunch.local_port,
            holepunch.have_stun ? holepunch.public_ip.c_str() : "missing",
            holepunch.public_port);

      // Session polling: the same member list / customData1 the push notifications
      // carry is also served by GET remotePlaySessions/{id}?view=v1.0.
      const auto pollInterval = std::chrono::milliseconds(2000);
      const auto pollMaxInterval = std::chrono::milliseconds(15000);
      auto pollDelay = pollInterval;
      auto lastPoll = std::chrono::steady_clock::now() - pollInterval;
      bool pollFailureLogged = false;
      auto poll_session = [&](bool logShape) {
        lastPoll = std::chrono::steady_clock::now();
        PsnSessionView view =
            psn_fetch_session_view(bearer, sessionId, client_duid, console_duid, logShape);
        if (view.fetched) {
          pollDelay = pollInterval;
        } else {
          if (!pollFailureLogged) {
            pollFailureLogged = true;
            NSLog(@"psn: poll: session view unavailable (%s)", view.error.c_str());
          }
          // Back off so an unusable view does not cost a request every 2 s.
          pollDelay = pollDelay < pollMaxInterval ? pollDelay * 2 : pollMaxInterval;
        }
        return view;
      };
      auto adopt_push_from_view = [&](const PsnSessionView& view) {
        if (ws != nullptr || view.push_fqdn.empty()) return;
        NSLog(@"psn: push fqdn found in the session view");
        open_push([NSString stringWithUTF8String:view.push_fqdn.c_str()]);
      };

      // The session member must be our own client duid; send the CTRL OFFER before the
      // remote-play command (Asobi: "repeated CTRL OFFER").
      bool selfJoined = false;
      bool pollShapeLogged = false;
      bool pollEverFetched = false;
      const auto selfDeadline = std::chrono::steady_clock::now() + std::chrono::seconds(15);
      while (!selfJoined && std::chrono::steady_clock::now() < selfDeadline) {
        if (ws == nullptr) {
          if (std::chrono::steady_clock::now() - lastPoll >= pollDelay) {
            PsnSessionView view = poll_session(!pollShapeLogged);
            if (view.fetched) {
              pollShapeLogged = true;
              pollEverFetched = true;
            }
            adopt_push_from_view(view);
            if (view.self_joined) {
              selfJoined = true;
              NSLog(@"psn: poll: client present in the session");
            } else if (view.fetched && view.member_count > 0) {
              // The view lists members without exposing our own duid; the create
              // call above succeeded, so keep going.
              selfJoined = true;
              NSLog(@"psn: poll: session visible (%lu member(s)), client_duid missing from the view",
                    (unsigned long)view.member_count);
            }
          }
          std::this_thread::sleep_for(std::chrono::milliseconds(200));
          continue;
        }
        reflet::WsFrame joinFrame;
        std::string joinError;
        if (!ws->read(1000, joinFrame, joinError)) {
          if (joinError == "timeout") continue;
          break;
        }
        if (joinFrame.opcode != 0x1 || joinFrame.payload.empty()) continue;
        NSData* joinData = [NSData dataWithBytes:joinFrame.payload.data()
                                          length:joinFrame.payload.size()];
        id joinJson = [NSJSONSerialization JSONObjectWithData:joinData options:0 error:nil];
        if (![joinJson isKindOfClass:[NSDictionary class]]) continue;
        NSDictionary* joinRoot = (NSDictionary*)joinJson;
        if (![joinRoot[@"dataType"] isEqualToString:
                 @"psn:sessionManager:sys:rps:members:created"]) {
          continue;
        }
        id joinBody = joinRoot[@"body"];
        id joinDataObj = [joinBody isKindOfClass:[NSDictionary class]]
                             ? ((NSDictionary*)joinBody)[@"data"]
                             : nil;
        id joinMembers = [joinDataObj isKindOfClass:[NSDictionary class]]
                             ? ((NSDictionary*)joinDataObj)[@"members"]
                             : nil;
        id joinFirst = [joinMembers isKindOfClass:[NSArray class]] &&
                               [joinMembers count] > 0
                           ? ((NSArray*)joinMembers)[0]
                           : nil;
        id joinDuid = [joinFirst isKindOfClass:[NSDictionary class]]
                          ? ((NSDictionary*)joinFirst)[@"deviceUniqueId"]
                          : nil;
        if ([joinDuid isKindOfClass:[NSString class]]) {
          std::string member = ((NSString*)joinDuid).UTF8String ?: "";
          std::string expected = client_duid;
          for (char& c : member) if (c >= 'A' && c <= 'F') c = static_cast<char>(c - 'A' + 'a');
          for (char& c : expected) if (c >= 'A' && c <= 'F') c = static_cast<char>(c - 'A' + 'a');
          if (member == expected) selfJoined = true;
        }
      }
      if (!selfJoined && ws == nullptr && !pollEverFetched) {
        // The session view is not readable with this token: the create call above
        // already returned a sessionId, so the join cannot be verified either way.
        selfJoined = true;
        NSLog(@"psn: poll: session view unavailable, client join not verified");
      }
      NSLog(@"psn: client joined=%d", selfJoined ? 1 : 0);
      if (!selfJoined) {
        close_push();
        return Error{ErrorCode::protocol,
                     "the client did not join the PSN session: reconnect the account "
                     "PSN via “Open the Sony page”"};
      }
      std::string offerFailure;
      // chiaki waits for the console's OFFER before sending its own; do not send
      // an unsolicited OFFER here.


      NSString* data1B64 = psn_base64(data1);
      NSString* data2B64 = psn_base64(data2);
      std::string commandFailure = psn_send_command(
          access_token, console_duid, account_id_decimal, sessionId.UTF8String ?: "",
          data1B64.UTF8String ?: "", data2B64.UTF8String ?: "");
      if (!commandFailure.empty()) {
        close_push();
        return Error{ErrorCode::protocol,
                     "PSN commande remote play refusee (" + commandFailure + ")"};
      }
      auto lastCommand = std::chrono::steady_clock::now();

      std::string customHex;
      bool gotCustom = false;
      bool memberJoined = false;
      bool consoleOfferSeen = false;
      bool punchDone = false;
      bool ctrlReady = false;
      bool punchDrained = false;
      unsigned int offerReq = 0;
      unsigned int acceptReq = 0;
      int offerAttempts = 0;
      int acceptAttempts = 0;
      std::uint16_t consoleSid = 0;
      std::array<std::uint8_t, 20> consoleHashed{};
      std::vector<reflet::PunchCandidate> consoleCandidates;
      reflet::PunchPacket punchIdentity;
      reflet::PunchOutcome punchOutcome;
      auto lastOffer = std::chrono::steady_clock::now();
      auto lastAccept = lastOffer;
      const auto customDeadline =
          std::chrono::steady_clock::now() + std::chrono::seconds(120);
      auto lastLog = std::chrono::steady_clock::now();
      auto lastPing = std::chrono::steady_clock::now();
      const auto commandStartedAt = std::chrono::steady_clock::now();
      bool consoleJoinedTimeSet = false;
      std::chrono::steady_clock::time_point consoleJoinedAt{};
      bool customDataTimeSet = false;
      std::chrono::steady_clock::time_point customDataAt{};
      bool probe_offer_sent = false;
      auto send_probe_offer = [&](const char* reason) {
        if (probe_offer_sent) return;
        probe_offer_sent = true;
        std::vector<reflet::PunchCandidate> candidates;
        for (const auto& candidate : holepunch.local_candidates) {
          if (candidate.type != "STUN") candidates.push_back(candidate);
        }
        if (candidates.empty()) return;
        const unsigned int req = holepunch.next_req_id++;
        offerFailure = psn_send_session_body(
            holepunch, psn_offer_body_with(holepunch, candidates, 0, req));
        NSLog(@"psn: OFFER sonde %s (reqId=%u, %lu candidat(s))", reason, req,
              (unsigned long)candidates.size());
      };

      while ((!gotCustom || !ctrlReady) &&
             std::chrono::steady_clock::now() < customDeadline) {
        const auto now = std::chrono::steady_clock::now();
        // Polling fallback: without the push websocket, member joins and
        // customData1 are read from the session view instead of notifications.
        if (now - lastPoll >= pollDelay) {
          PsnSessionView view = poll_session(!pollShapeLogged);
          if (view.fetched) pollShapeLogged = true;
          adopt_push_from_view(view);
          if (view.console_joined && !memberJoined) {
            memberJoined = true;
            consoleJoinedAt = now;
            consoleJoinedTimeSet = true;
            NSLog(@"psn: poll: the console joined the session");
          }
          const std::string& polled_custom =
              !view.console_custom_data1.empty()
                  ? view.console_custom_data1
                  : (!view.member_custom_data1.empty() ? view.member_custom_data1
                                                       : view.session_custom_data1);
          if (!polled_custom.empty() && !gotCustom) {
            if (polled_custom.size() == 32) {
              customHex = polled_custom;
              gotCustom = true;
              customDataAt = now;
              customDataTimeSet = true;
              NSLog(@"psn: poll : customData1 publie (source=%s)",
                    !view.console_custom_data1.empty()
                        ? "membre console"
                    : (!view.member_custom_data1.empty() ? "unidentified member"
                                                         : "session"));
            } else {
              NSLog(@"psn: poll: customData1 of unexpected size (%lu)",
                    (unsigned long)polled_custom.size());
            }
          }
        }
        const std::string push_note =
            ws == nullptr ? std::string(" ; PSN push unavailable, session poll only")
                          : std::string();
        if (!memberJoined && now - commandStartedAt > std::chrono::seconds(30)) {
          close_push();
          return Error{ErrorCode::protocol,
                       "the PS5 did not join the PSN session (console on, "
                       "connected to PSN, same local user, no PIN screen)" +
                           push_note};
        }
        if (memberJoined && !gotCustom && consoleJoinedTimeSet &&
            now - consoleJoinedAt > std::chrono::seconds(60)) {
          close_push();
          return Error{ErrorCode::protocol,
                       "PS5 Remote Play service stuck (customData1 missing): "
                       "fully power cycle the PS5 and test the official app" +
                           push_note};
        }
        if (memberJoined && gotCustom && !consoleOfferSeen && customDataTimeSet &&
            now - customDataAt > std::chrono::seconds(30)) {
          close_push();
          return Error{ErrorCode::protocol,
                       "the PS5 did not send a PSN OFFER (restart the PS5 and try again)" +
                           push_note};
        }
        if (memberJoined && !consoleOfferSeen) {
          UdpPeer probe_peer;
          auto probe = holepunch.socket.recv_from(
              std::chrono::milliseconds(100), probe_peer, 1500);
          if (probe) {
            const Bytes& datagram = probe.value();
            const std::uint32_t type =
                datagram.size() >= 4
                    ? ((static_cast<std::uint32_t>(datagram[0]) << 24) |
                       (static_cast<std::uint32_t>(datagram[1]) << 16) |
                       (static_cast<std::uint32_t>(datagram[2]) << 8) | datagram[3])
                    : 0;
            NSLog(@"psn: UDP received %lu b from %s:%u type=%08x",
                  (unsigned long)datagram.size(), probe_peer.address.c_str(),
                  probe_peer.port, type);
            if (is_punch_request(datagram)) {
              NSLog(@"psn: punch request console detectee");
            }
          }
        }
        if (consoleOfferSeen && !punchDone &&
            std::chrono::steady_clock::now() - lastOffer > std::chrono::seconds(5)) {
          if (offerAttempts >= 3) {
            std::string message = "PSN holepunch: ACK for the console OFFER missing";
            if (!offerFailure.empty()) message += " (" + offerFailure + ")";
            close_push();
            return Error{ErrorCode::protocol, message};
          }
          offerFailure = psn_send_session_body(
              holepunch, psn_offer_body(holepunch, 0, offerReq));
          ++offerAttempts;
          lastOffer = std::chrono::steady_clock::now();
          NSLog(@"psn: OFFER cible %s (reqId=%u, essai %d)",
                offerFailure.empty() ? "sent" : "echoue", offerReq, offerAttempts);
          if (!offerFailure.empty()) NSLog(@"psn: target OFFER error: %s",
                                           offerFailure.c_str());
        }
        if (punchDone && !ctrlReady &&
            std::chrono::steady_clock::now() - lastAccept > std::chrono::seconds(5)) {
          if (acceptAttempts >= 3) {
            std::string message =
                "PSN holepunch: ACCEPT not confirmed by the console";
            if (!offerFailure.empty()) message += " (" + offerFailure + ")";
            close_push();
            return Error{ErrorCode::protocol, message};
          }
          offerFailure = psn_send_session_body(
              holepunch, psn_accept_body(holepunch, consoleSid, acceptReq,
                                         psn_selected_candidate(holepunch, punchOutcome)));
          ++acceptAttempts;
          lastAccept = std::chrono::steady_clock::now();
          NSLog(@"psn: ACCEPT %s (reqId=%u, essai %d)",
                offerFailure.empty() ? "renvoye" : "echoue", acceptReq, acceptAttempts);
        }
        if (!memberJoined &&
            std::chrono::steady_clock::now() - lastCommand > std::chrono::seconds(10)) {
          lastCommand = std::chrono::steady_clock::now();
          std::string again = psn_send_command(access_token, console_duid, account_id_decimal,
                                               sessionId.UTF8String ?: "",
                                               data1B64.UTF8String ?: "",
                                               data2B64.UTF8String ?: "");
          NSLog(@"psn: commande renvoyee%s", again.empty() ? "" : " (failed)");
        }
        if (ws != nullptr &&
            std::chrono::steady_clock::now() - lastPing > std::chrono::seconds(5)) {
          lastPing = std::chrono::steady_clock::now();
          std::array<std::uint8_t, 0> empty{};
          ws->send(0x9, empty);
        }
        if (std::chrono::steady_clock::now() - lastLog > std::chrono::seconds(15)) {
          lastLog = std::chrono::steady_clock::now();
          NSLog(@"psn: waiting customData1=%d ctrl=%d (memberJoined=%d push=%d)",
                gotCustom ? 1 : 0, ctrlReady ? 1 : 0, memberJoined ? 1 : 0,
                ws ? 1 : 0);
        }

        if (ws == nullptr) {
          // Polling only: nothing to read on a websocket that was never opened.
          std::this_thread::sleep_for(std::chrono::milliseconds(200));
          continue;
        }
        reflet::WsFrame frame;
        std::string frameError;
        if (!ws->read(1000, frame, frameError)) {
          if (frameError == "timeout") continue;
          close_push();
          return Error{ErrorCode::protocol, "websocket PSN : " + frameError};
        }
        if (frame.opcode != 0x1 || frame.payload.empty()) continue;

        NSData* data = [NSData dataWithBytes:frame.payload.data() length:frame.payload.size()];
        id notificationJson =
            [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
        if (![notificationJson isKindOfClass:[NSDictionary class]]) continue;
        NSDictionary* root = (NSDictionary*)notificationJson;
        id dataType = root[@"dataType"];
        if (![dataType isKindOfClass:[NSString class]]) {
          NSLog(@"psn: raw notification=%@", root);
          continue;
        }
        os_log_with_type(OS_LOG_DEFAULT, OS_LOG_TYPE_DEFAULT, "psn: notify=%{public}@",
                         dataType);

        if ([dataType isEqualToString:@"psn:sessionManager:sys:remotePlaySession:created"]) {
          id body = root[@"body"];
          NSLog(@"psn: remotePlaySession:created %@", body ?: @{});
          continue;
        }
        if ([dataType isEqualToString:@"psn:sessionManager:sys:rps:members:created"]) {
          id body = root[@"body"];
          id bodyData = [body isKindOfClass:[NSDictionary class]]
                            ? ((NSDictionary*)body)[@"data"]
                            : nil;
          id membersList = [bodyData isKindOfClass:[NSDictionary class]]
                               ? ((NSDictionary*)bodyData)[@"members"]
                               : nil;
          id first = [membersList isKindOfClass:[NSArray class]] &&
                             [membersList count] > 0
                         ? ((NSArray*)membersList)[0]
                         : nil;
          id memberDuid = [first isKindOfClass:[NSDictionary class]]
                              ? ((NSDictionary*)first)[@"deviceUniqueId"]
                              : nil;
          if ([memberDuid isKindOfClass:[NSString class]]) {
            NSLog(@"psn: member duid=%@", memberDuid);
            std::string member = ((NSString*)memberDuid).UTF8String ?: "";
            std::string console = console_duid;
            for (char& c : member) {
              if (c >= 'A' && c <= 'F') c = static_cast<char>(c - 'A' + 'a');
            }
            for (char& c : console) {
              if (c >= 'A' && c <= 'F') c = static_cast<char>(c - 'A' + 'a');
            }
            if (member == console) {
              if (!memberJoined) {
                memberJoined = true;
                consoleJoinedAt = std::chrono::steady_clock::now();
                consoleJoinedTimeSet = true;
              }
            }
          }
          continue;
        }
        if ([dataType isEqualToString:@"psn:sessionManager:sys:rps:sessionMessage:created"]) {
          id body = root[@"body"];
          id bodyData = [body isKindOfClass:[NSDictionary class]]
                            ? ((NSDictionary*)body)[@"data"]
                            : nil;
          id message = [bodyData isKindOfClass:[NSDictionary class]]
                           ? ((NSDictionary*)bodyData)[@"sessionMessage"]
                           : nil;
          id payload = [message isKindOfClass:[NSDictionary class]]
                           ? ((NSDictionary*)message)[@"payload"]
                           : nil;
          if (![payload isKindOfClass:[NSString class]]) continue;

          os_log_with_type(OS_LOG_DEFAULT, OS_LOG_TYPE_DEFAULT,
                           "psn: console message=%{public}@", payload);
          PsnSessionMessage parsed;
          if (!psn_parse_session_message(((NSString*)payload).UTF8String, parsed)) {
            NSLog(@"psn: unreadable session message");
            continue;
          }
          os_log_with_type(OS_LOG_DEFAULT, OS_LOG_TYPE_DEFAULT,
                           "psn: session msg action=%{public}s reqId=%d error=%d "
                           "candidates=%lu",
                           parsed.action.c_str(), parsed.req_id, parsed.error,
                           (unsigned long)parsed.candidates.size());

          if (parsed.action == "OFFER" && parsed.has_conn_request) {
            if (!consoleOfferSeen) {
              reflet::Bytes hashed = reflet::base64_decode(parsed.local_hashed_id);
              if (parsed.sid == 0 || hashed.size() != 20 ||
                  parsed.candidates.empty()) {
                NSLog(@"psn: incomplete console offer");
                continue;
              }
              consoleSid = static_cast<std::uint16_t>(parsed.sid & 0xffff);
              std::memcpy(consoleHashed.data(), hashed.data(), 20);
              consoleCandidates.clear();
              for (const auto& candidate : parsed.candidates) {
                if (candidate.port <= 0 || candidate.port > 65535) continue;
                const std::uint16_t mapped_port =
                    candidate.mapped_port > 0 && candidate.mapped_port <= 65535
                        ? static_cast<std::uint16_t>(candidate.mapped_port)
                        : 0;
                consoleCandidates.push_back(
                    {candidate.type, candidate.addr, candidate.mapped_addr,
                     static_cast<std::uint16_t>(candidate.port), mapped_port});
              }
              if (consoleCandidates.empty()) {
                NSLog(@"psn: no usable console candidate");
                continue;
              }
              consoleOfferSeen = true;
              psn_send_session_body(holepunch, psn_result_body(parsed.req_id));
              offerReq = holepunch.next_req_id++;
              offerAttempts = 1;
              offerFailure = psn_send_session_body(
                  holepunch, psn_offer_body(holepunch, 0, offerReq));
              lastOffer = std::chrono::steady_clock::now();
              NSLog(@"psn: console offer received, %lu candidate(s), target OFFER %s reqId=%u",
                    (unsigned long)consoleCandidates.size(),
                    offerFailure.empty() ? "sent" : "echoue", offerReq);
              if (!offerFailure.empty()) NSLog(@"psn: target OFFER error: %s",
                                               offerFailure.c_str());
            } else {
              psn_send_session_body(holepunch, psn_result_body(parsed.req_id));
            }
            continue;
          }

          if (parsed.action == "RESULT" && consoleOfferSeen && !punchDone &&
              parsed.req_id == static_cast<int>(offerReq) && parsed.error != 0) {
            close_push();
            return Error{ErrorCode::protocol,
                         "PSN holepunch: OFFER refused (error " +
                             std::to_string(parsed.error) + ")"};
          }

          if (parsed.action == "RESULT" && consoleOfferSeen && !punchDone &&
              parsed.req_id == static_cast<int>(offerReq)) {
            punchIdentity = psn_punch_packet(holepunch, consoleHashed, consoleSid);
            auto punched = reflet::punch_candidates(
                holepunch.socket, punchIdentity, consoleCandidates,
                std::chrono::milliseconds(5000));
            if (!punched) {
              close_push();
              return Error{ErrorCode::protocol,
                           "PSN holepunch : " + punched.error().message};
            }
            punchOutcome = punched.value();
            punchDone = true;
            acceptReq = holepunch.next_req_id++;
            acceptAttempts = 1;
            offerFailure = psn_send_session_body(
                holepunch, psn_accept_body(holepunch, consoleSid, acceptReq,
                                           psn_selected_candidate(holepunch, punchOutcome)));
            lastAccept = std::chrono::steady_clock::now();
            NSLog(@"psn: ACCEPT %s (reqId=%u)", offerFailure.empty() ? "sent" : "echoue",
                  acceptReq);
            if (!offerFailure.empty()) NSLog(@"psn: ACCEPT error: %s",
                                             offerFailure.c_str());
            NSLog(@"psn: trou NAT %s:%u", punchOutcome.peer.address.c_str(),
                  punchOutcome.peer.port);
            continue;
          }

          if (parsed.action == "RESULT" && punchDone &&
              parsed.req_id == static_cast<int>(acceptReq) && parsed.error != 0) {
            close_push();
            return Error{ErrorCode::protocol,
                         "PSN holepunch: ACCEPT refused (error " +
                             std::to_string(parsed.error) + ")"};
          }

          if (parsed.action == "RESULT" && punchDone &&
              parsed.req_id == static_cast<int>(acceptReq)) {
            psn_send_session_body(holepunch, psn_result_body(parsed.req_id));
            if (!ctrlReady) {
              ctrlReady = true;
              if (!punchDrained) {
                punchDrained = true;
                auto drained = reflet::respond_to_punch_requests(
                    holepunch.socket, punchIdentity, punchOutcome.peer,
                    std::chrono::milliseconds(1000));
                if (!drained) NSLog(@"psn: drain punch : %s",
                                    drained.error().message.c_str());
              }
            }
            continue;
          }

          if (parsed.action == "ACCEPT") {
            psn_send_session_body(holepunch, psn_result_body(parsed.req_id));
            if (punchDone && !ctrlReady) {
              ctrlReady = true;
              if (!punchDrained) {
                punchDrained = true;
                auto drained = reflet::respond_to_punch_requests(
                    holepunch.socket, punchIdentity, punchOutcome.peer,
                    std::chrono::milliseconds(1000));
                if (!drained) NSLog(@"psn: drain punch : %s",
                                    drained.error().message.c_str());
              }
            }
            continue;
          }
          continue;
        }

        if (![dataType isEqualToString:@"psn:sessionManager:sys:rps:customData1:updated"]) {
          NSLog(@"psn: unknown notification %@", root);
          continue;
        }
        id body = root[@"body"];
        if (![body isKindOfClass:[NSDictionary class]]) continue;
        id bodyData = ((NSDictionary*)body)[@"data"];
        if (![bodyData isKindOfClass:[NSDictionary class]]) continue;
        id value = ((NSDictionary*)bodyData)[@"customData1"];
        if (![value isKindOfClass:[NSString class]] || ((NSString*)value).length != 32) {
          continue;
        }
        customHex = ((NSString*)value).UTF8String;
        if (!gotCustom) {
          gotCustom = true;
          customDataAt = std::chrono::steady_clock::now();
          customDataTimeSet = true;
          NSLog(@"psn: customData1 publie");
          send_probe_offer("customData1");
        }
      }
      if (!gotCustom) {
        const std::string push_note =
            ws == nullptr
                ? std::string(" ; PSN push unavailable (serveraddr 500?), the "
                              "session view does not publish customData1")
                : std::string();
        if (!memberJoined) {
          return Error{ErrorCode::protocol,
                       "the PS5 did not join the PSN session (console on, PSN "
                       "connected, same local user, no PIN screen)" +
                           push_note};
        }
        if (!offerFailure.empty()) {
          return Error{ErrorCode::protocol,
                       "PSN sessionMessage refused (" + offerFailure + ")"};
        }
        return Error{ErrorCode::protocol,
                     "PS5 Remote Play service stuck (customData1 missing): power "
                     "cycle the PS5 and test the official app" +
                         push_note};
      }
      if (!ctrlReady) {
        return Error{ErrorCode::protocol,
                     "PSN holepunch: control socket not established" +
                         (ws == nullptr
                              ? std::string(" (PSN push missing: the console OFFER is "
                                            "received only via notification)")
                              : std::string())};
      }

      // customData1 is base64-encoded twice (see chiaki's decode_customdata1).
      Bytes first = base64_decode(customHex);
      if (first.empty()) {
        return Error{ErrorCode::protocol, "PSN customData1: invalid base64"};
      }
      Bytes second = base64_decode(std::string(first.begin(), first.end()));
      if (second.size() < 16) {
        return Error{ErrorCode::protocol, "customData1 PSN : donnees trop courtes"};
      }
      std::memcpy(result.custom_data1.data(), second.data(), 16);
      result.local_ip = holepunch.local_ip;
      result.console_ip = punchOutcome.peer.address;
      result.ctrl_port = punchOutcome.peer.port;
      result.session_id = holepunch.session_id;
      result.sid_local = holepunch.sid_local;
      result.hashed_local = holepunch.hashed_local;
      result.next_req_id = holepunch.next_req_id;
      result.ctrl_socket = std::move(holepunch.socket);
      result.websocket = ws;
      session_guard.release();
      NSLog(@"psn: customData1 received, RUDP registration ready (%s:%u)",
            result.console_ip.c_str(), result.ctrl_port);
      return result;
    } @catch (NSException* exception) {
      NSString* reason = exception.reason ?: @"unknown";
      return Error{ErrorCode::protocol,
                   std::string("exception PSN: ") + (reason.UTF8String ?: "")};
    }
  }
#endif
}

void psn_delete_session(const std::string& access_token, const std::string& session_id) {
#if !defined(__APPLE__)
  (void)access_token;
  (void)session_id;
#else
  if (session_id.empty()) return;
  @autoreleasepool {
    @try {
      NSString* url = [NSString stringWithFormat:
          @"https://web.np.playstation.com/api/sessionManager/v1/remotePlaySessions/%@/"
           "members/me",
          [NSString stringWithUTF8String:session_id.c_str()]];
      NSInteger status = 0;
      NSString* error = nil;
      psn_json_request(@"DELETE", url,
                       [NSString stringWithUTF8String:access_token.c_str()], nil,
                       &status, NULL, &error);
      if (error.length > 0) {
        NSLog(@"psn: session deletion failed (HTTP %ld, %@)", (long)status, error);
      } else {
        NSLog(@"psn: session deleted (HTTP %ld)", (long)status);
      }
      AppConfig config = load_config();
      if (config.psn_session_id == session_id) {
        config.psn_session_id.clear();
        save_config(config);
      }
    } @catch (NSException* exception) {
      NSLog(@"psn: suppression session exception %@", exception.reason ?: @"unknown");
    }
  }
#endif
}

Result<PsnSession> psn_login_code(const std::string& code, const std::string& duid) {
#if !defined(__APPLE__)
  (void)code;
  (void)duid;
  return Error{ErrorCode::unavailable, "PSN login is only implemented on macOS"};
#else
  @autoreleasepool {
    @try {
      if (code.empty()) return Error{ErrorCode::invalid_argument, "empty sign-in code"};
      NSString* codeString = [NSString stringWithUTF8String:code.c_str()];

      NSString* scope = [NSString stringWithUTF8String:psn_holepunch_scope().c_str()];
      NSString* body = [NSString stringWithFormat:
          @"grant_type=authorization_code&code=%@&scope=%@&redirect_uri=%@",
          formEncode(codeString), formEncode(scope),
          formEncode([NSString stringWithUTF8String:kRpRedirect])];
      NSMutableURLRequest* tokenRequest = [NSMutableURLRequest
          requestWithURL:[NSURL URLWithString:[NSString stringWithUTF8String:kRpTokenUrl]]];
      tokenRequest.HTTPMethod = @"POST";
      [tokenRequest setValue:[NSString stringWithFormat:@"Basic %s", kRpBasicAuth]
          forHTTPHeaderField:@"Authorization"];
      [tokenRequest setValue:@"application/x-www-form-urlencoded"
          forHTTPHeaderField:@"Content-Type"];
      tokenRequest.HTTPBody = [body dataUsingEncoding:NSUTF8StringEncoding];
      tokenRequest.timeoutInterval = 20;

      Response tokenResponse = synchronousRequest(tokenRequest, NO);
      id tokenJson = tokenResponse.body.length > 0
                         ? [NSJSONSerialization JSONObjectWithData:tokenResponse.body
                                                           options:0
                                                             error:nil]
                         : nil;
      NSString* accessToken = [tokenJson isKindOfClass:[NSDictionary class]]
                                  ? ((NSDictionary*)tokenJson)[@"access_token"]
                                  : nil;
      if (![accessToken isKindOfClass:[NSString class]] || ((NSString*)accessToken).length == 0) {
        NSString* snippet = tokenResponse.body.length > 0
                                ? [[NSString alloc] initWithData:tokenResponse.body
                                                        encoding:NSUTF8StringEncoding]
                                : @"";
        if (snippet.length > 200) snippet = [snippet substringToIndex:200];
        return Error{ErrorCode::protocol,
                     "code exchange refused (HTTP " +
                         std::to_string(static_cast<long>(tokenResponse.status)) +
                         (snippet.length ? " : " + std::string(snippet.UTF8String) : "") + ")"};
      }

      id grantedScope = [tokenJson isKindOfClass:[NSDictionary class]]
                            ? ((NSDictionary*)tokenJson)[@"scope"]
                            : nil;
      if ([grantedScope isKindOfClass:[NSString class]]) {
        NSLog(@"psn: code token scopes=%@", grantedScope);
      }

      NSString* accountUrl = [NSString stringWithFormat:@"%s/%@", kRpTokenUrl, accessToken];
      NSMutableURLRequest* accountRequest =
          [NSMutableURLRequest requestWithURL:[NSURL URLWithString:accountUrl]];
      [accountRequest setValue:[NSString stringWithFormat:@"Basic %s", kRpBasicAuth]
          forHTTPHeaderField:@"Authorization"];
      [accountRequest setValue:@"application/json" forHTTPHeaderField:@"Accept"];
      accountRequest.timeoutInterval = 20;
      Response accountResponse = synchronousRequest(accountRequest, NO);
      id accountJson = accountResponse.body.length > 0
                           ? [NSJSONSerialization JSONObjectWithData:accountResponse.body
                                                             options:0
                                                               error:nil]
                           : nil;
      id userId = [accountJson isKindOfClass:[NSDictionary class]]
                      ? ((NSDictionary*)accountJson)[@"user_id"]
                      : nil;
      if (![userId isKindOfClass:[NSString class]]) {
        return Error{ErrorCode::protocol,
                     "account-id PSN introuvable (HTTP " +
                         std::to_string(static_cast<long>(accountResponse.status)) + ")"};
      }

      NSString* tokenString = (NSString*)accessToken;
      NSArray<NSString*>* tokenParts = [tokenString componentsSeparatedByString:@"."];
      NSLog(@"psn: access token length=%lu jwtParts=%lu",
            (unsigned long)tokenString.length, (unsigned long)tokenParts.count);
      if (tokenParts.count >= 2) {
        NSString* payload = tokenParts[1];
        payload = [payload stringByReplacingOccurrencesOfString:@"-" withString:@"+"];
        payload = [payload stringByReplacingOccurrencesOfString:@"_" withString:@"/"];
        while (payload.length % 4 != 0) payload = [payload stringByAppendingString:@"="];
        NSData* payloadData = [[NSData alloc] initWithBase64EncodedString:payload options:0];
        id claims = payloadData ? [NSJSONSerialization JSONObjectWithData:payloadData
                                                                 options:0
                                                                   error:nil]
                                : nil;
        if ([claims isKindOfClass:[NSDictionary class]]) {
          NSDictionary* claimsDict = (NSDictionary*)claims;
          NSLog(@"psn: jwt scope=%@ aud=%@ iss=%@ exp=%@",
                claimsDict[@"scope"] ?: @"?", claimsDict[@"aud"] ?: @"?",
                claimsDict[@"iss"] ?: @"?", claimsDict[@"exp"] ?: @"?");
        }
      }

      PsnSession session;
      session.access_token = tokenString.UTF8String ?: "";
      id refreshValue = tokenJson[@"refresh_token"];
      if ([refreshValue isKindOfClass:[NSString class]]) {
        session.refresh_token = ((NSString*)refreshValue).UTF8String ?: "";
      }
      session.account_id_decimal = ((NSString*)userId).UTF8String ?: "";
      unsigned long long value = strtoull(session.account_id_decimal.c_str(), nullptr, 10);
      session.account_id_base64 = account_id_base64_from_uint64(value);

      NSString* devicesUrl =
          @"https://web.np.playstation.com/api/cloudAssistedNavigation/v2/users/me/clients"
           "?platform=PS5&includeFields=device&limit=10&offset=0";
      NSMutableURLRequest* devices =
          [NSMutableURLRequest requestWithURL:[NSURL URLWithString:devicesUrl]];
      [devices setValue:[NSString stringWithFormat:@"Bearer %@", accessToken]
          forHTTPHeaderField:@"Authorization"];
      [devices setValue:@"RpNetHttpUtilImpl" forHTTPHeaderField:@"User-Agent"];
      devices.timeoutInterval = 15;
      Response devicesResponse = synchronousRequest(devices, NO);
      id devicesJson = devicesResponse.body.length > 0
                           ? [NSJSONSerialization JSONObjectWithData:devicesResponse.body
                                                             options:0
                                                               error:nil]
                           : nil;
      id clients = [devicesJson isKindOfClass:[NSDictionary class]]
                       ? ((NSDictionary*)devicesJson)[@"clients"]
                       : nil;
      if ([clients isKindOfClass:[NSArray class]]) {
        for (id clientObject in (NSArray*)clients) {
          if (![clientObject isKindOfClass:[NSDictionary class]]) continue;
          NSDictionary* client = (NSDictionary*)clientObject;
          if (std::getenv("REFLET_PSN_DEBUG") != nullptr) {
            NSLog(@"psn: raw client=%@", client);
          }
          PsnConsole console;
          id consoleDuid = client[@"duid"];
          if ([consoleDuid isKindOfClass:[NSString class]]) {
            console.duid = ((NSString*)consoleDuid).UTF8String;
          }
          id device = client[@"device"];
          if ([device isKindOfClass:[NSDictionary class]]) {
            id name = ((NSDictionary*)device)[@"name"];
            if ([name isKindOfClass:[NSString class]]) console.name = ((NSString*)name).UTF8String;
          }
          if (!console.duid.empty() || !console.name.empty()) {
            session.consoles.push_back(std::move(console));
          }
        }
      }
      (void)duid;
      NSLog(@"psn: login par code ok (account=%s, %lu console(s))",
            session.account_id_decimal.c_str(), (unsigned long)session.consoles.size());
      return session;
    } @catch (NSException* exception) {
      NSString* reason = exception.reason ?: @"unknown";
      return Error{ErrorCode::protocol,
                   std::string("exception PSN: ") + (reason.UTF8String ?: "")};
    }
  }
#endif
}

namespace {

Result<std::uint16_t> start_rudp(Rudp& rudp) {
  auto init = rudp.send_recv({}, 0, RudpPacketType::InitRequest,
                             RudpPacketType::InitResponse, 8, 3);
  if (!init) return init.error();
  const Bytes& init_data = init.value().data;
  Bytes cookie(init_data.begin() + 8, init_data.end());
  auto cookie_response = rudp.send_recv(cookie, 0, RudpPacketType::CookieRequest,
                                        RudpPacketType::CookieResponse, 2, 3);
  if (!cookie_response) return cookie_response.error();
  return cookie_response.value().remote_counter;
}

class PsnStreamingSessionImpl final : public PsnStreamingSession {
 public:
  PsnStreamingSessionImpl(PsnRemotePlayData data, PsnStreamStart start)
      : data_(std::move(data)), start_(std::move(start)) {
    transport_ = std::make_unique<UdpSocketTransport>(data_.ctrl_socket);
    rudp_ = std::make_unique<Rudp>(*transport_);
  }

  ~PsnStreamingSessionImpl() override {
    if (!data_.session_id.empty()) {
      psn_delete_session(start_.access_token, data_.session_id);
    }
  }

  Result<RegisteredHost> register_console(const RegistrationInput& input) override {
    if (!rudp_) return Error{ErrorCode::protocol, "lien RUDP PSN indisponible"};
    RegistrationInput filled = input;
    filled.psn = true;
    filled.psn_custom_data1 = data_.custom_data1;
    filled.psn_data1 = data_.data1;
    filled.psn_data2 = data_.data2;
    filled.host = data_.local_ip;
    if (filled.account_id_base64.empty()) {
      filled.account_id_base64 = start_.account_id_base64;
    }
    reflet::RegistrationMode mode = reflet::RegistrationMode::AccountId;
    if (const char* mode_env = std::getenv("REFLET_REGIST_MODE")) {
      const std::string value(mode_env);
      if (value == "e4") mode = reflet::RegistrationMode::AccountIdE4;
      if (value == "40") mode = reflet::RegistrationMode::AccountId40;
    }
    NSLog(@"psn: registration RUDP mode=%s", reflet::registration_mode_name(mode));
    auto host = register_console_psn(filled, mode, *rudp_,
                                     "remoteplay Windows", true, &remote_counter_);
    if (!host) {
      NSLog(@"psn: RUDP registration failed: %s", host.error().message.c_str());
      return host;
    }
    registered_ = true;
    NSLog(@"psn: registration RUDP ok, remote=%u", remote_counter_);
    return host;
  }

  Result<Bytes> http_request(std::string_view request) override {
    if (!registered_ || !rudp_) {
      return Error{ErrorCode::protocol, "PSN session not registered"};
    }
    // Match chiaki: session init opens its own RUDP session; after its FINISH,
    // CTRL opens another RUDP session. Each INIT/COOKIE yields the remote
    // counter used by the request that follows.
    if (std::getenv("REFLET_RUDP_NO_REINIT") == nullptr) {
      auto started = start_rudp(*rudp_);
      if (!started) {
        NSLog(@"psn: RUDP INIT/COOKIE failed: %s", started.error().message.c_str());
        return started.error();
      }
      remote_counter_ = started.value();
      need_rudp_restart_ = false;
    }
    const std::string first_line(request.substr(0, request.find("\r\n")));
    NSLog(@"psn: RUDP phase %s %s (remote=%u)", init_phase_ ? "init" : "ctrl",
          first_line.c_str(), remote_counter_);
    auto response = rudp_->send_recv(
        std::span<const std::uint8_t>(
            reinterpret_cast<const std::uint8_t*>(request.data()), request.size()),
        remote_counter_, RudpPacketType::SessionMessage, RudpPacketType::CtrlMessage, 2, 3);
    if (!response) {
      NSLog(@"psn: RUDP HTTP failed: %s", response.error().message.c_str());
      return response.error();
    }
    NSLog(@"psn: RUDP HTTP response %lu bytes", (unsigned long)response.value().data.size());
    if (init_phase_) {
      // The session init is a complete RUDP transaction: ACK + FINISH.
      auto finished = rudp_->send_recv({}, response.value().remote_counter,
                                       RudpPacketType::Ack, RudpPacketType::Finish, 0, 3);
      (void)finished;
      init_phase_ = false;
      need_rudp_restart_ = true;
    } else {
      // The CTRL HTTP response stays on the RUDP session for the CTRL frames.
      auto acked = rudp_->send_ack(response.value().remote_counter);
      if (!acked) return acked.error();
    }
    remote_counter_ = response.value().remote_counter;
    if (response.value().data.size() < 2) {
      return Error{ErrorCode::protocol, "empty PSN RUDP HTTP response"};
    }
    return Bytes(response.value().data.begin() + 2, response.value().data.end());
  }

  std::unique_ptr<CtrlLink> make_ctrl_link(RpCrypt crypt,
                                           std::uint64_t send_counter) override {
    if (!rudp_) return nullptr;
    return std::make_unique<RudpCtrlLink>(*rudp_, std::move(crypt), send_counter);
  }

  Result<PsnDataChannel> punch_data() override {
    if (!registered_) return Error{ErrorCode::protocol, "PSN session not registered"};
    auto ws = std::static_pointer_cast<PsnWebSocket>(data_.websocket);
    if (!ws) {
      return Error{ErrorCode::protocol,
                   "PSN DATA channel unavailable: no push notification (serveraddr "
                   "unavailable), the DATA channel console OFFER is only received via "
                   "websocket"};
    }

    PsnHolepunchState channel;
    channel.session_id = data_.session_id;
    channel.console_duid = start_.console_duid;
    channel.account_id_decimal = start_.account_id_decimal;
    channel.bearer = start_.access_token;
    std::string error;
    if (!psn_prepare_holepunch(channel, error)) {
      return Error{ErrorCode::protocol, "PSN DATA : " + error};
    }
    channel.next_req_id = data_.next_req_id;
    NSLog(@"psn: DATA holepunch local %s:%u, stun %s:%u", channel.local_ip.c_str(),
          channel.local_port, channel.have_stun ? channel.public_ip.c_str() : "missing",
          channel.public_port);

    bool offer_seen = false;
    bool punch_done = false;
    bool accepted = false;
    unsigned int offer_req = 0;
    unsigned int accept_req = 0;
    int offer_attempts = 0;
    int accept_attempts = 0;
    std::uint16_t console_sid = 0;
    std::array<std::uint8_t, 20> console_hashed{};
    std::vector<PunchCandidate> console_candidates;
    PunchPacket identity;
    PunchOutcome outcome;
    auto last_offer = std::chrono::steady_clock::now();
    auto last_accept = last_offer;
    auto last_probe = last_offer;
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(30);

    // The PS5 only emits its own OFFER after it receives ours, so probe the
    // DATA port as soon as the control hole is established, and repeat until
    // the console answers.
    std::vector<PunchCandidate> probe;
    for (const auto& candidate : channel.local_candidates) {
      if (candidate.type != "STUN") probe.push_back(candidate);
    }
    auto send_probe = [&]() -> std::string {
      if (probe.empty()) return std::string();
      offer_req = channel.next_req_id++;
      auto failure = psn_send_session_body(
          channel, psn_offer_body_with(channel, probe, 0, offer_req));
      last_probe = std::chrono::steady_clock::now();
      NSLog(@"psn: DATA OFFER probe sent (reqId=%u)", offer_req);
      return failure;
    };
    {
      auto failure = send_probe();
      if (!failure.empty()) {
        return Error{ErrorCode::protocol, "PSN DATA OFFER sonde : " + failure};
      }
    }

    while (!accepted && std::chrono::steady_clock::now() < deadline) {
      const auto now = std::chrono::steady_clock::now();
      if (!offer_seen && now - last_probe > std::chrono::seconds(3)) {
        auto failure = send_probe();
        if (!failure.empty()) {
          return Error{ErrorCode::protocol, "PSN DATA OFFER sonde : " + failure};
        }
      }
      if (offer_seen && !punch_done &&
          now - last_offer > std::chrono::seconds(5)) {
        if (offer_attempts >= 3) {
          return Error{ErrorCode::protocol, "PSN DATA: client OFFER without ACK"};
        }
        auto failure = psn_send_session_body(
            channel, psn_offer_body(channel, 0, offer_req));
        if (!failure.empty()) return Error{ErrorCode::protocol, "PSN DATA OFFER : " + failure};
        ++offer_attempts;
        last_offer = now;
      }
      if (punch_done && !accepted &&
          now - last_accept > std::chrono::seconds(5)) {
        if (accept_attempts >= 3) {
          return Error{ErrorCode::protocol, "PSN DATA: ACCEPT not confirmed"};
        }
        auto failure = psn_send_session_body(
            channel, psn_accept_body(channel, console_sid, accept_req,
                                     psn_selected_candidate(channel, outcome)));
        if (!failure.empty()) return Error{ErrorCode::protocol, "PSN DATA ACCEPT : " + failure};
        ++accept_attempts;
        last_accept = now;
      }

      reflet::WsFrame frame;
      std::string frame_error;
      if (!ws->read(1000, frame, frame_error)) {
        if (frame_error == "timeout") continue;
        return Error{ErrorCode::protocol, "websocket PSN DATA : " + frame_error};
      }
      if (frame.opcode != 0x1 || frame.payload.empty()) continue;
      NSData* data = [NSData dataWithBytes:frame.payload.data()
                                    length:frame.payload.size()];
      id notification_json =
          [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
      if (![notification_json isKindOfClass:[NSDictionary class]]) continue;
      NSDictionary* root = (NSDictionary*)notification_json;
      if (![root[@"dataType"] isEqualToString:
               @"psn:sessionManager:sys:rps:sessionMessage:created"]) {
        continue;
      }
      id body = root[@"body"];
      id body_data = [body isKindOfClass:[NSDictionary class]]
                         ? ((NSDictionary*)body)[@"data"]
                         : nil;
      id message = [body_data isKindOfClass:[NSDictionary class]]
                       ? ((NSDictionary*)body_data)[@"sessionMessage"]
                       : nil;
      id payload = [message isKindOfClass:[NSDictionary class]]
                       ? ((NSDictionary*)message)[@"payload"]
                       : nil;
      if (![payload isKindOfClass:[NSString class]]) continue;

      PsnSessionMessage parsed;
      if (!psn_parse_session_message(((NSString*)payload).UTF8String, parsed)) continue;
      NSLog(@"psn: DATA message action=%s reqId=%d error=%d candidats=%lu",
            parsed.action.c_str(), parsed.req_id, parsed.error,
            (unsigned long)parsed.candidates.size());

      if (parsed.action == "OFFER" && parsed.has_conn_request) {
        if (!offer_seen) {
          reflet::Bytes hashed = reflet::base64_decode(parsed.local_hashed_id);
          if (parsed.sid == 0 || hashed.size() != 20 || parsed.candidates.empty()) {
            NSLog(@"psn: incomplete console DATA offer");
            continue;
          }
          console_sid = static_cast<std::uint16_t>(parsed.sid & 0xffff);
          std::memcpy(console_hashed.data(), hashed.data(), 20);
          console_candidates.clear();
          for (const auto& candidate : parsed.candidates) {
            if (candidate.port <= 0 || candidate.port > 65535) continue;
            const std::uint16_t mapped_port =
                candidate.mapped_port > 0 && candidate.mapped_port <= 65535
                    ? static_cast<std::uint16_t>(candidate.mapped_port)
                    : 0;
            console_candidates.push_back(
                {candidate.type, candidate.addr, candidate.mapped_addr,
                 static_cast<std::uint16_t>(candidate.port), mapped_port});
          }
          if (console_candidates.empty()) continue;
          offer_seen = true;
          psn_send_session_body(channel, psn_result_body(parsed.req_id));
          offer_req = channel.next_req_id++;
          offer_attempts = 1;
          auto failure = psn_send_session_body(
              channel, psn_offer_body(channel, 0, offer_req));
          last_offer = std::chrono::steady_clock::now();
          NSLog(@"psn: console DATA offer received, target OFFER %s reqId=%u",
                failure.empty() ? "sent" : "echoue", offer_req);
          if (!failure.empty()) {
            return Error{ErrorCode::protocol, "PSN DATA OFFER : " + failure};
          }
        } else {
          psn_send_session_body(channel, psn_result_body(parsed.req_id));
        }
        continue;
      }

      if (parsed.action == "RESULT" && offer_seen && !punch_done &&
          parsed.req_id == static_cast<int>(offer_req)) {
        if (parsed.error != 0) {
          return Error{ErrorCode::protocol,
                       "PSN DATA OFFER refused (error " +
                           std::to_string(parsed.error) + ")"};
        }
        identity = psn_punch_packet(channel, console_hashed, console_sid);
        auto punched = punch_candidates(channel.socket, identity, console_candidates,
                                        std::chrono::milliseconds(5000));
        if (!punched) {
          return Error{ErrorCode::protocol, "PSN DATA punch : " + punched.error().message};
        }
        outcome = punched.value();
        punch_done = true;
        accept_req = channel.next_req_id++;
        accept_attempts = 1;
        auto failure = psn_send_session_body(
            channel, psn_accept_body(channel, console_sid, accept_req,
                                     psn_selected_candidate(channel, outcome)));
        last_accept = std::chrono::steady_clock::now();
        NSLog(@"psn: DATA ACCEPT %s reqId=%u, trou %s:%u",
              failure.empty() ? "sent" : "echoue", accept_req,
              outcome.peer.address.c_str(), outcome.peer.port);
        if (!failure.empty()) return Error{ErrorCode::protocol, "PSN DATA ACCEPT : " + failure};
        continue;
      }

      if (parsed.action == "RESULT" && punch_done &&
          parsed.req_id == static_cast<int>(accept_req)) {
        psn_send_session_body(channel, psn_result_body(parsed.req_id));
        accepted = true;
        continue;
      }
      if (parsed.action == "ACCEPT") {
        psn_send_session_body(channel, psn_result_body(parsed.req_id));
        if (punch_done) accepted = true;
        continue;
      }
    }

    if (!accepted) {
      return Error{ErrorCode::protocol,
                   "PSN DATA: the console did not finish the DATA holepunch"};
    }
    auto drained = respond_to_punch_requests(channel.socket, identity, outcome.peer,
                                             std::chrono::milliseconds(1000));
    if (!drained) {
      NSLog(@"psn: DATA drain punch : %s", drained.error().message.c_str());
    }
    ws->close();
    PsnDataChannel result;
    result.socket = std::move(channel.socket);
    result.peer_address = outcome.peer.address;
    result.peer_port = outcome.peer.port;
    return result;
  }

  Result<bool> switch_to_stream() override {
    if (!rudp_) return Error{ErrorCode::protocol, "lien RUDP PSN indisponible"};
    // Let the console process the feature-enable frames we just sent, while
    // keeping its pending CTRL frames acknowledged.
    const auto warmup = std::chrono::steady_clock::now() + std::chrono::milliseconds(800);
    while (std::chrono::steady_clock::now() < warmup) {
      auto pending = rudp_->recv(std::chrono::milliseconds(200));
      if (!pending) {
        if (pending.error().code == ErrorCode::io) continue;
        return pending.error();
      }
      if (pending.value().type == RudpPacketType::CtrlMessage) {
        auto acked = rudp_->send_ack(pending.value().remote_counter);
        if (!acked) return acked.error();
      }
    }
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(12);
    auto last_send = std::chrono::steady_clock::time_point{};
    while (std::chrono::steady_clock::now() < deadline) {
      const auto now = std::chrono::steady_clock::now();
      if (last_send.time_since_epoch().count() == 0 ||
          now - last_send >= std::chrono::seconds(2)) {
        auto sent = rudp_->send_switch_to_stream();
        if (!sent) return sent;
        last_send = now;
      }
      auto left = std::chrono::duration_cast<std::chrono::milliseconds>(
          deadline - std::chrono::steady_clock::now());
      if (left.count() <= 0) break;
      if (left > std::chrono::milliseconds(800)) left = std::chrono::milliseconds(800);
      auto received = rudp_->recv(left);
      if (!received) {
        if (received.error().code == ErrorCode::io) continue;
        return received.error();
      }
      NSLog(@"psn: switch recv type=0x%x", static_cast<unsigned>(received.value().type));
      if (received.value().type == RudpPacketType::StreamConnectionSwitchAck) {
        NSLog(@"psn: switch to stream ACK received");
        return true;
      }
      // The console confirms the switch with CTRL message 0x34, which may ride
      // inside a 0x02/0x12/0x26/0x36 RUDP packet.
      for (const RudpMessage* raw = &received.value(); raw != nullptr;
           raw = raw->sub.get()) {
        if (raw->type == RudpPacketType::CtrlMessage ||
            raw->subtype == 0x12 || raw->subtype == 0x26 || raw->subtype == 0x36) {
          auto acked = rudp_->send_ack(raw->remote_counter);
          if (!acked) return acked.error();
          std::size_t offset = 2;
          if (raw->subtype == 0x12) {
            offset = 8;
          } else if (raw->subtype == 0x26) {
            offset = 6;
          }
          if (raw->data.size() >= offset + 8) {
            CtrlHeader header;
            if (decode_ctrl_header(
                    std::span<const std::uint8_t>(raw->data).subspan(offset), header) &&
                header.type == 0x34) {
              NSLog(@"psn: switch to stream ACK ctrl 0x34 received");
              return true;
            }
          }
        }
      }
    }
    return Error{ErrorCode::protocol, "PSN: switch to stream ACK missing"};
  }

  std::string console_ip() const override { return data_.console_ip; }
  std::uint16_t ctrl_port() const override { return data_.ctrl_port; }

 private:
  PsnRemotePlayData data_;
  PsnStreamStart start_;
  std::unique_ptr<UdpSocketTransport> transport_;
  std::unique_ptr<Rudp> rudp_;
  std::uint16_t remote_counter_{0};
  bool registered_{false};
  bool init_phase_{true};
  bool need_rudp_restart_{false};
};

}  // namespace

Result<std::unique_ptr<PsnStreamingSession>> psn_remote_play_stream(
    const PsnStreamStart& start) {
  auto data = psn_remote_play_data(start.access_token, start.account_id_decimal,
                                   start.console_duid, start.client_duid);
  if (!data) return data.error();
  return std::unique_ptr<PsnStreamingSession>(
      new PsnStreamingSessionImpl(std::move(data.value()), start));
}

}  // namespace reflet

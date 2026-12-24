// javac --release 21 -proc:none -g:none with Spring MVC 6.1.13 and jakarta.servlet-api 6.0.0.
package mvc;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.context.annotation.Profile;
import org.springframework.core.annotation.Order;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.RestController;
import org.springframework.web.servlet.HandlerInterceptor;
import org.springframework.web.servlet.config.annotation.EnableWebMvc;
import org.springframework.web.servlet.config.annotation.InterceptorRegistry;
import org.springframework.web.servlet.config.annotation.WebMvcConfigurer;

class Trace implements HandlerInterceptor {
  static final List<String> calls = new ArrayList<>();

  @Override
  public boolean preHandle(HttpServletRequest req, HttpServletResponse res, Object handler) {
    calls.add(getClass().getSimpleName());
    return true;
  }
}

class Books extends Trace {}
class Pages extends Trace {}
class First extends Trace {}
class Zeta extends Trace {}
class Alpha extends Trace {}
class Preview extends Trace {}
class Locale extends Trace {}
class Late extends Trace {}

@RestController
class BookController {
  @GetMapping({"/books/{id}", "/books/{id}/page", "/other", "/dynamic", "/shelf/{id}", "/shelf"})
  String get() {
    Trace.calls.add("controller");
    return "ok";
  }
}

@Configuration
@EnableWebMvc
@Order(20)
public class BookMvc implements WebMvcConfigurer {
  private final Zeta zeta = new Zeta();

  @Bean
  public HandlerInterceptor pages() {
    return new Pages();
  }

  @Override
  public void addInterceptors(InterceptorRegistry registry) {
    var books = registry.addInterceptor(new Books());
    books.addPathPatterns("/books/**", "/shelf/**").addPathPatterns("/books/{id}");
    books.excludePathPatterns("/books/index").excludePathPatterns(Arrays.asList("/shelf/skip", "/books/omit"));
    books.order(20).order(-10);
    registry.addInterceptor(zeta).excludePathPatterns("/other");
    registry.addInterceptor(new Alpha());
    registry.addInterceptor(new First()).order(-30000).addPathPatterns(List.of("/books/*", "/shelf/*"));
    registry.addInterceptor(pages()).addPathPatterns("/books/{id}/page").order(8);
    registry.addInterceptor(new Books()).addPathPatterns("/books/42").order(100000);
    registry.addInterceptor(new Late()).order(Integer.getInteger("mvc.test.order", 1)).addPathPatterns("/dynamic");
  }

  public void unrelated(InterceptorRegistry registry) {
    registry.addInterceptor(new Late()).addPathPatterns("/unused");
  }
}

@Configuration
@Order(10)
class Locales implements WebMvcConfigurer {
  @Override
  public void addInterceptors(InterceptorRegistry registry) {
    registry.addInterceptor(new Locale()).addPathPatterns("/books/**");
  }
}

@Configuration
@Profile("preview")
class PreviewConfig implements WebMvcConfigurer {
  @Override
  public void addInterceptors(InterceptorRegistry registry) {
    registry.addInterceptor(new Preview()).addPathPatterns("/books/**").order(-90);
  }
}
